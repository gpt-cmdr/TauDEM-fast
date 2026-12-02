// SPDX-License-Identifier: GPL-3.0-only
//! `pipeline --mode tiled`: the fused tiled pipeline
//! ([`taudem_fast::pipeline_tiled`]) from a DEM GeoTIFF, with each requested
//! output written by a background tile writer, within `--max-memory`, and
//! with `--cog-dir` `fim-commander`'s four COG products
//! ([`taudem_fast::cog`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taudem_fast::area_tiled::AreaOptions;
use taudem_fast::cog::{self, CogFile, CogProduct, CogTiles};
use taudem_fast::d8_tiled::SteepSchedule;
use taudem_fast::pipeline_tiled::{
    PipelineOptions, PipelineOutcome, PipelinePlan, PipelineSinks, PipelineStats,
    pipeline_tiled_in, plan,
};
use taudem_fast::threshold::{STREAM_NODATA, threshold};
use taudem_fast::tiling::{
    AsyncTileWriter, ExecutionOptions, HaloWindow, Rect, TileCache, TileId, TileSpec, workers,
};
use taudem_fast::{DIRECTION_NODATA, FEL_NODATA, SCALAR_NODATA, profile};
use terrio::{RasterDataset, RasterElement};

use crate::io::{CogRequest, P_NODATA, Raster, Result, band_bytes, tile_writer};

/// The output flags, in the order outputs are reported.
const OUTPUTS: [&str; 6] = ["-fel", "-sd8", "-p", "-ad8", "--ad8-nc", "-src"];

pub struct Run {
    pub cells: u64,
    /// Opening the inputs and planning.
    pub open: Duration,
    /// Reading the DEM's tiles, summed over the workers and divided by
    /// their count (it overlaps compute).
    pub read: Duration,
    pub compute: Duration,
    /// Finishing the writers after the last tile.
    pub write: Duration,
}

/// An optional background writer and its sink.
struct Output<T> {
    path: String,
    writer: AsyncTileWriter<T>,
}

fn writer<T: RasterElement + Default>(
    flags: &HashMap<&str, &str>,
    flag: &str,
    header: &RasterDataset,
    plan: &PipelinePlan,
    nodata: f64,
) -> Result<Option<Output<T>>> {
    let Some(&path) = flags.get(flag) else {
        return Ok(None);
    };
    let queue = 2 * plan.workers;
    let writer = tile_writer::<T>(path, header, &plan.spec, nodata, queue)
        .map_err(|error| format!("writing {path}: {error}"))?;
    Ok(Some(Output {
        path: path.to_owned(),
        writer,
    }))
}

/// The four COG products of one attempt (a wavefront rerun makes new ones).
pub(crate) struct Cogs {
    pub(crate) fel: CogTiles,
    pub(crate) p: CogTiles,
    pub(crate) area: CogTiles,
    pub(crate) edge: CogTiles,
    slots: Arc<cog::WriterSlots>,
}

impl Cogs {
    pub(crate) fn create(
        request: &CogRequest,
        header: &RasterDataset,
        spec: TileSpec,
        cache: &TileCache,
        slots: usize,
        maps_d8: bool,
    ) -> Result<Self> {
        let header = cog::cog_header(header);
        let slots = cog::WriterSlots::new(slots);
        let tiles = |product: CogProduct| -> Result<CogTiles> {
            let path = request.dir.join(product.file_name());
            let file = CogFile::create(&path, &header)
                .map_err(|error| format!("writing {}: {error}", path.display()))?;
            let name = product.name();
            let slots = Some(slots.clone());
            Ok(match product {
                CogProduct::EdgeContamination => {
                    CogTiles::new_codes(file, spec, cache, name, slots)?
                }
                CogProduct::FlowDirection if maps_d8 => {
                    CogTiles::new_codes(file, spec, cache, name, slots)?
                }
                _ => CogTiles::new(file, spec, cache, name, true, slots)?,
            })
        };
        // Give the background writers all four products as soon as their
        // tiles are ready, including the two produced together in Pass E.
        Ok(Self {
            fel: tiles(CogProduct::FilledDem)?,
            p: tiles(CogProduct::FlowDirection)?,
            area: tiles(CogProduct::FlowAccumulationSqmi)?,
            edge: tiles(CogProduct::EdgeContamination)?,
            slots,
        })
    }

    pub(crate) fn slots(&self) -> Arc<cog::WriterSlots> {
        Arc::clone(&self.slots)
    }

    pub(crate) fn split(self) -> (CogTiles, [(CogTiles, CogProduct); 3]) {
        (
            self.fel,
            [
                (self.p, CogProduct::FlowDirection),
                (self.area, CogProduct::FlowAccumulationSqmi),
                (self.edge, CogProduct::EdgeContamination),
            ],
        )
    }

    pub(crate) fn finish(self) -> Result<()> {
        let (fel, rest) = self.split();
        finish_cogs(std::iter::once((fel, CogProduct::FilledDem)).chain(rest))
    }
}

pub(crate) fn finish_cogs(
    products: impl IntoIterator<Item = (CogTiles, CogProduct)>,
) -> Result<()> {
    for (tiles, product) in products {
        let span = profile::span(format!("write.cog.{}", product.name()));
        let start = Instant::now();
        tiles
            .finish()
            .map_err(|error| format!("writing {}: {error}", product.file_name()))?;
        drop(span);
        profile::count_named(
            &format!("write.cog.{}.finish_us", product.name()),
            start.elapsed().as_micros() as u64,
        );
    }
    Ok(())
}

fn finish<T: RasterElement + Default>(output: Option<Output<T>>, name: &str) -> Result<()> {
    if let Some(Output { path, writer }) = output {
        let stats = writer
            .finish()
            .map_err(|error| format!("writing {path}: {error}"))?;
        stats.record_profile(name);
    }
    Ok(())
}

pub fn run(
    flags: &HashMap<&str, &str>,
    execution: &ExecutionOptions,
    check_contamination: bool,
    cutoff: f32,
    cog: Option<&CogRequest>,
) -> Result<Run> {
    let start = Instant::now();
    let mut raster = Raster::open(flags["-z"])?;
    let mut mask = flags
        .get("-depmask")
        .map(|path| Raster::open(path))
        .transpose()?;
    if let Some(mask) = &mask {
        raster.check_mask(mask)?;
    }
    let (width, height) = raster.dimensions();
    let spacing = raster.spacing()?;
    let threads = workers::threads();
    let area = AreaOptions::new(check_contamination);
    let outputs = OUTPUTS.iter().filter(|f| flags.contains_key(*f)).count();
    let layout = |execution: &ExecutionOptions| {
        plan(
            width,
            height,
            execution,
            raster.block_size(),
            threads,
            &area,
            outputs,
        )
    };
    let mut plan = layout(execution)?;
    // A striped DEM's halos come from full-width bands the reader keeps, and
    // a streaming COG writer holds slabs of full rows.
    let (tw, th) = plan.spec.tile_size();
    let bands = band_bytes(&raster, tw, th);
    // Streaming COG writers overlap the passes after theirs; two may write
    // at once (directions still being written while Pass E's areas start)
    // when they take at most a quarter of the budget, else one.
    let writer_bytes = cog::streaming_bytes(width);
    let cog_slots = if 8 * writer_bytes <= execution.memory_budget() {
        2
    } else {
        1
    };
    let cog_bytes = cog.map_or(0, |_| cog_slots * writer_bytes);
    if bands + cog_bytes > 0 {
        let budget = execution.memory_budget();
        let reduced = ExecutionOptions {
            max_memory: Some(budget.saturating_sub(bands + cog_bytes).max(1 << 20)),
            ..execution.clone()
        };
        plan = layout(&reduced)?;
        plan.budget = budget;
        plan.reserve_bytes += bands;
        plan.writer_bytes += cog_bytes;
    }
    let sqmi_per_cell = match cog {
        Some(request) => Some(cog::sqmi_per_cell(match request.cell_area_sqft {
            Some(area) => area,
            None => cog::cell_area_sqft(raster.header.geo_transform(), &raster.header.crs())
                .map_err(|error| format!("--cog-dir: {error}; give --cell-area-sqft"))?,
        })),
        None => None,
    };
    report_plan(&plan);
    let mut options = PipelineOptions {
        nodata: raster.nodata(),
        four_way: flags.contains_key("-4"),
        has_mask: mask.is_some(),
        area,
        schedule: SteepSchedule::Parallel,
        row_major: cog.is_some(),
    };
    let header = raster.header.clone();
    let dem = raster.tile_reader()?;
    let mask_reader = mask.as_mut().map(Raster::tile_reader).transpose()?;
    let read_ns = AtomicU64::new(0);
    let read = |halo: HaloWindow, z: &mut [f32], cells: Option<&mut [u8]>| {
        let start = Instant::now();
        dem.halo(&halo, z)?;
        if let (Some(reader), Some(cells)) = (&mask_reader, cells) {
            reader.mask(halo.core, cells)?;
        }
        read_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        Ok(())
    };
    let open = start.elapsed();

    let start = Instant::now();
    let spec = plan.spec;
    let codes: Mutex<Vec<Vec<i16>>> = Mutex::new(Vec::new());
    let (stats, write) = loop {
        let fel = writer::<f32>(flags, "-fel", &header, &plan, f64::from(FEL_NODATA))?;
        let sd8 = writer::<f32>(flags, "-sd8", &header, &plan, f64::from(SCALAR_NODATA))?;
        let p = writer::<i16>(flags, "-p", &header, &plan, f64::from(P_NODATA))?;
        let ad8 = writer::<f32>(flags, "-ad8", &header, &plan, f64::from(SCALAR_NODATA))?;
        let ad8_nc = writer::<f32>(flags, "--ad8-nc", &header, &plan, f64::from(SCALAR_NODATA))?;
        let src = writer::<i16>(flags, "-src", &header, &plan, f64::from(STREAM_NODATA))?;
        let cache = TileCache::new(execution.cache_config(plan.cache_bytes));
        let cogs = cog
            .map(|request| Cogs::create(request, &header, spec, &cache, cog_slots as usize, true))
            .transpose()?;
        let fel_sink = fel.as_ref().map(|o| o.writer.sink());
        let sd8_sink = sd8.as_ref().map(|o| o.writer.sink());
        let p_sink = p.as_ref().map(|o| o.writer.sink());
        let ad8_sink = ad8.as_ref().map(|o| o.writer.sink());
        let nc_sink = ad8_nc.as_ref().map(|o| o.writer.sink());
        let src_sink = src.as_ref().map(|o| o.writer.sink());
        let fel_out = |id: TileId, data: &[f32]| {
            if let Some(sink) = &fel_sink {
                sink.submit_region(spec.rect(id), data)?;
            }
            if let Some(cogs) = &cogs {
                cogs.fel.submit_map(id, data, cog::filled_value)?;
            }
            Ok(())
        };
        let directions_out = |id: TileId, data: &[u8]| {
            let cogs = cogs.as_ref().expect("COG products");
            cogs.p.submit_codes(id, data)
        };
        let edge_out = |id: TileId, _: Rect, checked: &[f32], valid: &[u8]| {
            let cogs = cogs.as_ref().expect("COG products");
            let flags: Vec<_> = valid
                .iter()
                .zip(checked)
                .map(|(&valid, &area)| cog::edge_code(valid != 0, area))
                .collect();
            cogs.edge.submit_codes(id, &flags)
        };
        let sd8_out = |id: TileId, data: &[f32]| {
            sd8_sink
                .as_ref()
                .unwrap()
                .submit_region(spec.rect(id), data)
        };
        let p_out = |id: TileId, data: &[u8]| {
            let mut buffer = codes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop()
                .unwrap_or_default();
            buffer.clear();
            buffer.extend(data.iter().map(|&code| {
                if code == DIRECTION_NODATA {
                    P_NODATA
                } else {
                    i16::from(code)
                }
            }));
            let result = p_sink
                .as_ref()
                .unwrap()
                .submit_region(spec.rect(id), &buffer);
            codes.lock().unwrap_or_else(|p| p.into_inner()).push(buffer);
            result
        };
        let ad8_out = |id: TileId, rect, data: &[f32]| {
            if let Some(sink) = &ad8_sink {
                sink.submit_region(rect, data)?;
            }
            if let (Some(cogs), Some(factor)) = (&cogs, sqmi_per_cell) {
                cogs.area
                    .submit_map(id, data, |area| cog::accumulation_value(area, factor))?;
            }
            if let Some(sink) = &src_sink {
                let mut buffer = codes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pop()
                    .unwrap_or_default();
                buffer.resize(data.len(), 0);
                threshold(data, SCALAR_NODATA, cutoff, None, &mut buffer);
                let result = sink.submit_region(rect, &buffer);
                codes.lock().unwrap_or_else(|p| p.into_inner()).push(buffer);
                result?;
            }
            Ok(())
        };
        let ad8_nc_out =
            |_: TileId, rect, data: &[f32]| nc_sink.as_ref().unwrap().submit_region(rect, data);
        let with_cogs = cogs.is_some();
        let sinks = PipelineSinks {
            fel: (fel.is_some() || with_cogs).then_some(&fel_out as _),
            sd8: sd8.is_some().then_some(&sd8_out as _),
            p: p.is_some().then_some(&p_out as _),
            ad8: (ad8.is_some() || src.is_some() || with_cogs).then_some(&ad8_out as _),
            ad8_nc: ad8_nc.is_some().then_some(&ad8_nc_out as _),
            directions: with_cogs.then_some(&directions_out as _),
            edge: with_cogs.then_some(&edge_out as _),
        };
        let outcome = pipeline_tiled_in(&plan, &options, &spacing, &cache, &read, &sinks)?;
        drop((fel_sink, sd8_sink, p_sink, ad8_sink, nc_sink, src_sink));
        match outcome {
            PipelineOutcome::Done(stats) => {
                let finishing = Instant::now();
                finish(fel, "fel")?;
                finish(sd8, "sd8")?;
                finish(p, "p")?;
                finish(ad8, "ad8")?;
                finish(ad8_nc, "ad8_nc")?;
                finish(src, "src")?;
                if let Some(cogs) = cogs {
                    cogs.finish()?;
                }
                break (stats, finishing.elapsed());
            }
            PipelineOutcome::CrossingDetected => {
                // Abandon every output and apply the crossing rule exactly.
                drop((fel, sd8, p, ad8, ad8_nc, src, cogs));
                profile::count("pipeline.wavefront_restarts", 1);
                println!("Pipeline: crossing candidate found; rerunning in wavefront order");
                options.schedule = SteepSchedule::Wavefront;
            }
        }
    };
    let elapsed = start.elapsed();
    stats.record_profile();
    report(&stats);
    let read =
        Duration::from_nanos(read_ns.load(Relaxed) / plan.workers.max(1) as u64).min(elapsed);
    Ok(Run {
        cells: width as u64 * height as u64,
        open,
        read,
        compute: elapsed.saturating_sub(write),
        write,
    })
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 20) as f64
}

pub(crate) fn report_plan(plan: &PipelinePlan) {
    let (tw, th) = plan.spec.tile_size();
    println!(
        "Tiled pipeline: {} tiles of {tw} x {th}, {} workers; budget {:.0} MiB = cache {:.0} + \
         workers {:.0} ({:.0} each) + perimeters {:.0} + writers {:.0} + reserve {:.0}",
        plan.spec.tile_count(),
        plan.workers,
        mib(plan.budget),
        mib(plan.cache_bytes),
        mib(plan.workers as u64 * plan.worker_bytes),
        mib(plan.worker_bytes),
        mib(plan.perimeter_bytes),
        mib(plan.writer_bytes),
        mib(plan.reserve_bytes),
    );
}

pub(crate) fn report(stats: &PipelineStats) {
    let describe = |name: &str| match name {
        "pass_a" => "Pass A (PitRemove Pass 1, spill graph)",
        "pass_b" => "Pass B (PitRemove Pass 2 + D8 steep, sd8, tile flats)",
        "pass_c" => "Pass C (D8 flats across tiles)",
        "pass_d" => "Pass D (AreaD8 Pass 1)",
        "solve_area" => "AreaD8 perimeter solve",
        "pass_e" => "Pass E (AreaD8 Pass 2)",
        _ => "pass",
    };
    for pass in &stats.passes {
        let c = &pass.cache;
        println!(
            "{} time: {:.6}  [heap peak {:.0} MiB; codec {:.0} MiB in, {:.1} s compress, \
             {:.1} s decompress; spill {:.0} MiB out, {:.0} MiB in]",
            describe(pass.name),
            pass.seconds,
            mib(pass.heap_peak),
            mib(c.compress_in_bytes),
            c.compress_seconds,
            c.decompress_seconds,
            mib(c.spill_write_bytes),
            mib(c.spill_read_bytes),
        );
        if let Some(t) = pass.process {
            println!(
                "    cpu {:.1} s user, {:.1} s kernel, {} page faults",
                t.user_s, t.kernel_s, t.page_faults
            );
        }
    }
    let d8 = &stats.d8;
    println!(
        "Tiled D8: {} flat cells, {} routed inside tiles, {} in {} edge tiles across {} passes",
        d8.flat_cells,
        d8.interior_cells,
        d8.deferred_cells,
        d8.deferred_tiles,
        d8.passes.len()
    );
    for (i, p) in d8.passes.iter().enumerate() {
        println!(
            "Tiled D8 flat pass {}: {} cells in {} tiles, {} rounds, {} tile loads, {:.3} s",
            i + 1,
            p.cells,
            p.tiles,
            p.rounds,
            p.relax_loads,
            p.seconds
        );
    }
    let g = &stats.area;
    println!(
        "Tiled AreaD8: {} exits, max area {}, {} exits replayed in {} tiles",
        g.nodes, g.max_area, g.replay_nodes, g.replay_tiles
    );
    let c = &stats.cache;
    println!(
        "Tile cache: budget {:.0} MiB, peak resident {:.0} MiB (raw {:.0}, compressed {:.0}), \
         peak spilled {:.0} MiB",
        mib(c.budget_bytes),
        mib(c.peak_resident_bytes),
        mib(c.peak_ram_bytes),
        mib(c.peak_compressed_bytes),
        mib(c.peak_spilled_bytes)
    );
}
