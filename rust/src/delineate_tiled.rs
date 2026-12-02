// SPDX-License-Identifier: GPL-3.0-only
//! `delineate --mode tiled`: PitRemove, D8FlowDir, dual AreaD8, Threshold
//! and the four COGs in the fused tiled pipeline
//! ([`taudem_rs::pipeline_tiled`]), within `--max-memory`.
//!
//! StreamNet and the catchment polygonizer are not tiled yet (WP-D7B), so
//! this mode keeps what they read as whole grids, filled tile by tile: the
//! final D8 codes (1 byte per cell, from Pass B or C), the stream mask
//! (1 byte, from Pass E) and the DEM's valid cells and edge flags (a bit
//! each, from Pass E). The filled elevations StreamNet needs at stream
//! cells wait compressed in the pipeline's tile cache from Pass B until
//! Pass E has thresholded the tile. After the pipeline, StreamNet adds its
//! label (4 bytes) and order (2 bytes) grids and its sparse stream graph,
//! as in memory: about 8.3 bytes per cell plus about 60 bytes per stream
//! cell, which `--max-memory` does not cover.

use std::cell::UnsafeCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use serde_json::json;
use taudem_rs::area_tiled::AreaOptions;
use taudem_rs::cog;
use taudem_rs::d8_tiled::SteepSchedule;
use taudem_rs::pipeline_tiled::{
    PipelineOptions, PipelineOutcome, PipelinePlan, PipelineSinks, pipeline_tiled_in, plan,
};
use taudem_rs::streamnet::StreamSample;
use taudem_rs::threshold::{STREAM_NODATA, threshold};
use taudem_rs::tiling::{
    AsyncTileWriter, ExecutionOptions, HaloWindow, Rect, StoreOptions, Tier, TileCache, TileId,
    workers,
};
use taudem_rs::{DIRECTION_NODATA, FEL_NODATA, SCALAR_NODATA, profile};
use terrio::{RasterDataset, RasterElement};

use crate::delineate::{Context, Drainage};
use crate::io::{CogRequest, P_NODATA, Raster, Result, band_bytes, tile_writer};
use crate::tiled_pipeline::{Cogs, report, report_plan};

/// Bytes per cell of the whole grids kept for StreamNet during the
/// pipeline: codes, stream mask, valid and edge bits.
const RESIDENT_BYTES_PER_CELL: f64 = 2.25;

/// The RAM the compressed filled tiles may hold before they spill.
const FILLED_CACHE_BYTES: u64 = 64 << 20;

/// A whole grid written tile by tile: every tile's core is disjoint, and
/// each is written by one worker at a time.
struct TileGrid<T> {
    width: usize,
    data: UnsafeCell<Vec<T>>,
}

// SAFETY: `write` touches only the cells of one tile's core rectangle, and
// the pipeline delivers each tile's directions (Pass B or C) and areas
// (Pass E) exactly once, so concurrent writes never overlap; the grid is
// read only after the pipeline has returned.
unsafe impl<T: Send> Sync for TileGrid<T> {}

impl<T: Copy> TileGrid<T> {
    fn new(width: usize, height: usize, fill: T) -> Self {
        Self {
            width,
            data: UnsafeCell::new(vec![fill; width * height]),
        }
    }

    fn write(&self, rect: Rect, values: impl Iterator<Item = T>) {
        // SAFETY: see the `Sync` implementation.
        let data = unsafe { &mut *self.data.get() };
        let mut values = values;
        for row in rect.y..rect.bottom() {
            let start = row * self.width + rect.x;
            for cell in &mut data[start..start + rect.width] {
                *cell = values.next().expect("a value per core cell");
            }
        }
    }

    fn get(&self, x: usize, y: usize) -> T {
        // SAFETY: called for a tile whose cells are no longer written.
        unsafe { (&*self.data.get())[y * self.width + x] }
    }

    fn into_inner(self) -> Vec<T> {
        self.data.into_inner()
    }
}

fn atomic_bits(cells: usize) -> Vec<AtomicU64> {
    (0..cells.div_ceil(64)).map(|_| AtomicU64::new(0)).collect()
}

fn set_bit(bits: &[AtomicU64], i: usize) {
    bits[i / 64].fetch_or(1 << (i % 64), Relaxed);
}

/// A background native writer.
struct Native<T> {
    path: String,
    writer: AsyncTileWriter<T>,
}

impl<T: RasterElement + Default> Native<T> {
    fn create(
        context: &Context<'_>,
        name: &str,
        header: &RasterDataset,
        plan: &PipelinePlan,
        nodata: f64,
    ) -> Result<Option<Self>> {
        let Some(path) = context.request.native(name) else {
            return Ok(None);
        };
        let writer = tile_writer::<T>(&path, header, &plan.spec, nodata, 2 * plan.workers)
            .map_err(|e| format!("writing {path}: {e}"))?;
        Ok(Some(Self { path, writer }))
    }

    fn finish(this: Option<Self>, name: &str) -> Result<()> {
        if let Some(Self { path, writer }) = this {
            let stats = writer
                .finish()
                .map_err(|e| format!("writing {path}: {e}"))?;
            stats.record_profile(name);
        }
        Ok(())
    }
}

/// The native files written as tiles; the rest come from whole grids.
const TILED_NATIVES: [&str; 6] = [
    "filled_dem.tif",
    "d8_slope.tif",
    "d8.tif",
    "d8_area_cells.tif",
    "d8_area_checked.tif",
    "stream_mask.tif",
];

pub fn drainage(context: &mut Context<'_>, mut raster: Raster) -> Result<Drainage> {
    let request = context.request;
    let execution = &request.execution;
    let grid = raster.grid()?;
    let (width, height) = (grid.width(), grid.height());
    let cells = grid.cells();
    let threads = workers::threads();
    let edge_check = request.edge_check;
    let area = AreaOptions::new(edge_check);
    let natives = TILED_NATIVES
        .iter()
        .filter(|name| request.native(name).is_some())
        .count();
    let layout = |execution: &ExecutionOptions| {
        plan(
            width,
            height,
            execution,
            raster.block_size(),
            threads,
            &area,
            natives,
        )
    };
    let mut plan = layout(execution)?;
    // Charge the striped reader's bands, the streaming COG writers and the
    // grids kept for StreamNet to the budget, as `pipeline` does.
    let (tw, th) = plan.spec.tile_size();
    let bands = band_bytes(&raster, tw, th);
    let writer_bytes = cog::streaming_bytes(width);
    let cog_slots: u64 = if 8 * writer_bytes <= execution.memory_budget() {
        2
    } else {
        1
    };
    let resident = (cells as f64 * RESIDENT_BYTES_PER_CELL) as u64 + FILLED_CACHE_BYTES;
    let budget = execution.memory_budget();
    if resident + bands + cog_slots * writer_bytes >= budget {
        println!(
            "delineate: the grids kept for StreamNet ({:.0} MiB) leave little of --max-memory \
             ({:.0} MiB) for the tiled pipeline",
            resident as f64 / (1u64 << 20) as f64,
            budget as f64 / (1u64 << 20) as f64
        );
    }
    let reduced = ExecutionOptions {
        max_memory: Some(
            budget
                .saturating_sub(bands + cog_slots * writer_bytes + resident)
                .max(64 << 20),
        ),
        ..execution.clone()
    };
    plan = layout(&reduced)?;
    plan.budget = budget;
    plan.reserve_bytes += bands + resident;
    plan.writer_bytes += cog_slots * writer_bytes;
    report_plan(&plan);

    let header = context.header.clone();
    let mut options = PipelineOptions {
        nodata: raster.nodata(),
        four_way: false,
        has_mask: false,
        area,
        schedule: SteepSchedule::Parallel,
        row_major: true,
    };
    let dem = raster.tile_reader()?;
    let read = |halo: HaloWindow, z: &mut [f32], _: Option<&mut [u8]>| dem.halo(&halo, z);
    let spec = plan.spec;
    let cutoff = context.cutoff.value;
    let cog_request = CogRequest {
        dir: request.out.clone(),
        cell_area_sqft: None,
    };
    let factor = context.sqmi_per_cell;

    let stage = context.stages.begin("tiled_pipeline");
    let start = Instant::now();
    let directions = TileGrid::new(width, height, DIRECTION_NODATA);
    let source = TileGrid::new(width, height, 0u8);
    let valid = atomic_bits(cells);
    let edge = atomic_bits(cells);
    let samples: Mutex<Vec<StreamSample>> = Mutex::new(Vec::new());
    let shorts: Mutex<Vec<Vec<i16>>> = Mutex::new(Vec::new());
    let stats = loop {
        let fel_out = Native::<f32>::create(
            context,
            "filled_dem.tif",
            &header,
            &plan,
            f64::from(FEL_NODATA),
        )?;
        let sd8_out = Native::<f32>::create(
            context,
            "d8_slope.tif",
            &header,
            &plan,
            f64::from(SCALAR_NODATA),
        )?;
        let p_out = Native::<i16>::create(context, "d8.tif", &header, &plan, f64::from(P_NODATA))?;
        let ad8_out = Native::<f32>::create(
            context,
            "d8_area_cells.tif",
            &header,
            &plan,
            f64::from(SCALAR_NODATA),
        )?;
        let checked_out = if edge_check {
            None
        } else {
            Native::<f32>::create(
                context,
                "d8_area_checked.tif",
                &header,
                &plan,
                f64::from(SCALAR_NODATA),
            )?
        };
        let src_out = Native::<i16>::create(
            context,
            "stream_mask.tif",
            &header,
            &plan,
            f64::from(STREAM_NODATA),
        )?;
        let cache = TileCache::new(execution.cache_config(plan.cache_bytes));
        let cogs = Cogs::create(&cog_request, &header, spec, &cache, cog_slots as usize)?;
        // Filled tiles wait for Pass E's stream cells, compressed, in a
        // store of their own that spills to the scratch directory: in the
        // pipeline's cache they would crowd out the layers its passes
        // reuse (ELC at 8G: 427 s instead of 147 s).
        let filled_cache = TileCache::new(execution.cache_config(FILLED_CACHE_BYTES));
        let filled = filled_cache.store::<f32>(
            "delineate.filled",
            StoreOptions {
                initial: Tier::Compressed,
                ..StoreOptions::default()
            },
        );
        for bits in [&valid, &edge] {
            bits.iter().for_each(|w| w.store(0, Relaxed));
        }
        samples.lock().unwrap_or_else(|p| p.into_inner()).clear();

        let fel_sink = |id: TileId, data: &[f32]| {
            if let Some(out) = &fel_out {
                out.writer.submit_region(spec.rect(id), data)?;
            }
            cogs.fel.submit_map(id, data, cog::filled_value)?;
            filled.put(id, data)
        };
        let sd8_sink = |id: TileId, data: &[f32]| {
            let out = sd8_out.as_ref().expect("d8_slope requested");
            out.writer.submit_region(spec.rect(id), data)
        };
        let to_codes = |data: &[u8]| {
            let mut buffer = shorts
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
            buffer
        };
        let give_back = |buffer: Vec<i16>| {
            shorts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(buffer);
        };
        let p_sink = |id: TileId, data: &[u8]| {
            let rect = spec.rect(id);
            directions.write(rect, data.iter().copied());
            if let Some(out) = &p_out {
                let codes = to_codes(data);
                let result = out.writer.submit_region(rect, &codes);
                give_back(codes);
                result?;
            }
            Ok(())
        };
        let directions_sink =
            |id: TileId, data: &[u8]| cogs.p.submit_map(id, data, cog::direction_value);
        // The primary area: COG, natives, Threshold and StreamNet's samples.
        let ad8_sink = |id: TileId, rect: Rect, data: &[f32]| {
            cogs.area
                .submit_map(id, data, |a| cog::accumulation_value(a, factor))?;
            if let Some(out) = &ad8_out {
                out.writer.submit_region(rect, data)?;
            }
            let mut codes = shorts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop()
                .unwrap_or_default();
            codes.resize(data.len(), 0);
            threshold(data, SCALAR_NODATA, cutoff, None, &mut codes);
            source.write(rect, codes.iter().map(|&c| u8::from(c == 1)));
            let written = src_out
                .as_ref()
                .map_or(Ok(()), |out| out.writer.submit_region(rect, &codes));
            let mut found = Vec::new();
            for (i, &c) in codes.iter().enumerate() {
                let (x, y) = (rect.x + i % rect.width, rect.y + i / rect.width);
                if c == 1 && (1..=8).contains(&directions.get(x, y)) {
                    found.push(StreamSample {
                        cell: (y * width + x) as u32,
                        elevation: 0.0,
                        area: data[i],
                        outlet_id: None,
                    });
                }
            }
            give_back(codes);
            written?;
            match filled.take(id)? {
                Some(z) if !found.is_empty() => {
                    for sample in &mut found {
                        let cell = sample.cell as usize;
                        let (x, y) = (cell % width, cell / width);
                        sample.elevation = z[(y - rect.y) * rect.width + (x - rect.x)];
                    }
                    samples
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .extend(found);
                }
                Some(_) => {}
                None if found.is_empty() => {}
                None => {
                    return Err(taudem_rs::tiling::Error::Invalid(format!(
                        "no filled tile kept for {id:?}"
                    )));
                }
            }
            Ok(())
        };
        // The checked area and the DEM's valid cells.
        let edge_sink = |id: TileId, rect: Rect, checked: &[f32], valid_cells: &[u8]| {
            for (i, (&ok, &a)) in valid_cells.iter().zip(checked).enumerate() {
                let cell = (rect.y + i / rect.width) * width + rect.x + i % rect.width;
                if ok != 0 {
                    set_bit(&valid, cell);
                    if a == SCALAR_NODATA {
                        set_bit(&edge, cell);
                    }
                }
            }
            if let Some(out) = &checked_out {
                out.writer.submit_region(rect, checked)?;
            }
            cogs.edge.submit_with(id, |values| {
                values.extend(
                    valid_cells
                        .iter()
                        .zip(checked)
                        .map(|(&v, &a)| cog::edge_value(v != 0, a)),
                );
            })
        };
        let sinks = PipelineSinks {
            fel: Some(&fel_sink),
            sd8: sd8_out.is_some().then_some(&sd8_sink as _),
            p: Some(&p_sink),
            ad8: Some(&ad8_sink),
            ad8_nc: None,
            directions: Some(&directions_sink),
            edge: Some(&edge_sink),
        };
        let outcome = pipeline_tiled_in(&plan, &options, &context.spacing, &cache, &read, &sinks)?;
        match outcome {
            PipelineOutcome::Done(stats) => {
                let finishing = context.stages.begin("tiled_pipeline.finish_writers");
                Native::finish(fel_out, "fel")?;
                Native::finish(sd8_out, "sd8")?;
                Native::finish(p_out, "p")?;
                Native::finish(ad8_out, "ad8")?;
                Native::finish(checked_out, "ad8_checked")?;
                Native::finish(src_out, "src")?;
                cogs.finish()?;
                drop(filled);
                context.stages.end(finishing);
                break stats;
            }
            PipelineOutcome::CrossingDetected => {
                drop((fel_out, sd8_out, p_out, ad8_out, checked_out, src_out, cogs));
                profile::count("pipeline.wavefront_restarts", 1);
                println!("delineate: crossing candidate found; rerunning in wavefront order");
                options.schedule = SteepSchedule::Wavefront;
            }
        }
    };
    if edge_check
        && let (Some(from), Some(to)) = (
            request.native("d8_area_cells.tif"),
            request.native("d8_area_checked.tif"),
        )
    {
        std::fs::copy(&from, &to).map_err(|e| format!("writing {to}: {e}"))?;
    }
    stats.record_profile();
    report(&stats);
    let elapsed = start.elapsed().as_secs_f64();
    context.stages.end(stage);
    for pass in &stats.passes {
        context.stages.records.push(json!({
            "stage": format!("tiled_pipeline.{}", pass.name),
            "seconds": pass.seconds,
            "heap_peak_bytes": pass.heap_peak,
        }));
    }
    context
        .counts
        .push(("tiled_pipeline_seconds", json!(elapsed)));
    context
        .counts
        .push(("tile_size", json!(spec.tile_size().0)));
    context.counts.push(("tiles", json!(spec.tile_count())));
    context
        .counts
        .push(("cache_budget_bytes", json!(plan.cache_bytes)));
    context.counts.push((
        "cache_peak_spilled_bytes",
        json!(stats.cache.peak_spilled_bytes),
    ));
    drop(dem);

    let mut samples = samples.into_inner().unwrap_or_else(|p| p.into_inner());
    samples.sort_unstable_by_key(|s| s.cell);
    let into_bits = |bits: Vec<AtomicU64>| bits.into_iter().map(AtomicU64::into_inner).collect();
    Ok(Drainage {
        grid,
        direction: directions.into_inner(),
        source: source.into_inner(),
        samples,
        valid: into_bits(valid),
        edge: into_bits(edge),
    })
}
