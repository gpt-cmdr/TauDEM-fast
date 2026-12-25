// SPDX-License-Identifier: GPL-3.0-only
//! Out-of-core delineation and StreamNet.

mod dinfinity;
mod labels;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::Instant;

use rayon::prelude::*;
use serde_json::{Value, json};
use taudem_fast::area_tiled::AreaOptions;
use taudem_fast::cog::{self, CogProduct};
use taudem_fast::d8_tiled::SteepSchedule;
use taudem_fast::dinf_tiled;
use taudem_fast::pipeline_tiled::{
    PipelineOptions, PipelineOutcome, PipelinePlan, PipelineSinks, pipeline_tiled_in_with_codes,
    plan,
};
use taudem_fast::polygonize;
use taudem_fast::streamnet::{SparseSample, WATERSHED_NODATA, sparse_streamnet};
use taudem_fast::streamnet_tiled::Watersheds;
use taudem_fast::threshold::{STREAM_NODATA, threshold};
use taudem_fast::tiling::{
    self, AsyncTileWriter, ExecutionOptions, HaloWindow, Rect, StoreOptions, Tier, TileCache,
    TileId, TileSpec, workers,
};
use taudem_fast::{DIRECTION_NODATA, FEL_NODATA, SCALAR_NODATA, profile};
use terrio::{RasterDataset, RasterElement};

use crate::delineate::{Context, write_streams, write_vectors};
use crate::io::{CogRequest, P_NODATA, Raster, Result, band_bytes, tile_writer};
use crate::polygonize_cmd::{GridInfo, Qa};
use crate::tiled_pipeline::{Cogs, finish_cogs, report, report_plan};
use labels::{LabelSource, LabelTiles};

const VALID: u8 = 1;
const EDGE: u8 = 2;

/// Reserve for the peak of samples, nodes, links, coordinates, queues,
/// and the downstream vector representation, including spare capacities.
const STREAM_BYTES_PER_SAMPLE: u64 = 640;

#[derive(Default)]
struct ThresholdHits {
    count: u64,
    samples: Vec<SparseSample>,
}

struct PostEBudget {
    requested: u64,
    effective: u64,
    hard: u64,
    reason: Option<&'static str>,
}

impl PostEBudget {
    fn new(requested: u64, hard: u64) -> Self {
        Self {
            requested,
            effective: requested,
            hard,
            reason: None,
        }
    }

    fn admit(&mut self, needed: u64, reason: &'static str) -> Result<()> {
        if needed > self.hard {
            return Err(format!(
                "{reason} needs at least {needed} bytes ({:.3} GiB), above --max-memory-hard ({} bytes)",
                needed as f64 / (1u64 << 30) as f64,
                self.hard,
            )
            .into());
        }
        if needed > self.effective {
            self.effective = needed;
            self.reason = Some(reason);
            eprintln!(
                "warning: tiled delineate raised --max-memory from {} to {} bytes for {reason} (hard ceiling {} bytes)",
                self.requested, self.effective, self.hard,
            );
        }
        Ok(())
    }

    fn raise_record(&self) -> Option<Value> {
        self.reason.map(|reason| {
            json!({
                "requested_bytes": self.requested,
                "effective_bytes": self.effective,
                "reason": reason,
            })
        })
    }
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

/// Native D8 files written during the fused pipeline.
const TILED_NATIVES: [&str; 6] = [
    "filled_dem.tif",
    "d8_slope.tif",
    "d8.tif",
    "d8_area_cells.tif",
    "d8_area_checked.tif",
    "stream_mask.tif",
];

pub(crate) fn run(
    context: &mut Context<'_>,
    mut raster: Raster,
    info: &GridInfo,
    qa: Qa,
) -> Result<Value> {
    let request = context.request;
    let execution = &request.execution;
    let (width, height) = raster.dimensions();
    let threads = workers::threads();
    let edge_check = request.edge_check;
    let maps_d8 = context.dinf_units.is_none();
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
    let preferred = layout(execution)?;
    let reader_bytes = |spec: TileSpec| {
        let (tw, th) = spec.tile_size();
        band_bytes(&raster, tw, th)
    };
    let dinf_perimeter = |spec| {
        if maps_d8 {
            0
        } else {
            dinf_tiled::perimeter_bytes(spec)
        }
    };
    let writer_bytes = cog::streaming_bytes(width);
    let budget = execution.memory_budget();
    let hard = request.hard_memory_bytes;
    // Maintain the original Pass A–E layout and bound the samples kept in
    // Pass E even if the threshold is too dense for the hard ceiling.
    let max_samples = hard / 2 / STREAM_BYTES_PER_SAMPLE;
    let resident = 64 * (budget / 2 / STREAM_BYTES_PER_SAMPLE);
    let plan_for = |slots| -> Result<PipelinePlan> {
        let reserve = reader_bytes(preferred.spec)
            + slots * writer_bytes
            + resident
            + dinf_perimeter(preferred.spec);
        let reduced_budget = budget
            .checked_sub(reserve)
            .ok_or("--max-memory is too small for delineate's reader and COG buffers")?;
        let mut plan = layout(&ExecutionOptions {
            max_memory: Some(reduced_budget),
            ..execution.clone()
        })?;
        plan.budget = budget;
        plan.reserve_bytes += reader_bytes(plan.spec) + resident + dinf_perimeter(plan.spec);
        plan.writer_bytes += slots * writer_bytes;
        let committed = plan.reserve_bytes
            + plan.perimeter_bytes
            + plan.writer_bytes
            + plan.workers as u64 * plan.worker_bytes;
        if !maps_d8 {
            plan.cache_bytes = plan.cache_bytes.min(budget.saturating_sub(committed));
        }
        if committed + plan.cache_bytes > budget {
            return Err("--max-memory is too small for the delineate tile plan".into());
        }
        Ok(plan)
    };
    let prefer_two = 4 * writer_bytes <= budget;
    let plan1 = plan_for(1)?;
    let (cog_slots, plan) = match prefer_two.then(|| plan_for(2)) {
        Some(Ok(plan2))
            if plan2.spec == plan1.spec
                && plan2.workers == plan1.workers
                && plan2.cache_bytes >= plan1.cache_bytes / 2 =>
        {
            (2, plan2)
        }
        _ => (1, plan1),
    };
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
    let factor = context.sqmi_per_cell;
    let cog_request = CogRequest {
        dir: request.out.clone(),
        sqmi_per_cell: factor,
    };

    let (tw, th) = spec.tile_size();
    let area_perimeter_bytes = 16 * 2 * (tw + th) as u64 * spec.tile_count() as u64;
    // Once Pass C finishes and drops the PitRemove/D8 flat perimeters, Pass E
    // holds only AreaD8's smaller perimeter table. If a second COG writer slot
    // fits within the requested budget at that point, grant it as Pass E starts
    // so flow_accumulation_sqmi begins immediately instead of queuing behind
    // flow_direction.
    let pass_e_allows_two = maps_d8
        && cog_slots < 2
        && plan
            .cache_bytes
            .saturating_add(plan.reserve_bytes)
            .saturating_add(plan.workers as u64 * plan.worker_bytes)
            .saturating_add(area_perimeter_bytes)
            .saturating_add(2 * writer_bytes)
            <= budget;
    let stage = context.stages.begin("tiled_pipeline");
    let start = Instant::now();
    let shorts: Mutex<Vec<Vec<i16>>> = Mutex::new(Vec::new());
    let (stats, directions, coverage, pending_cogs, cog_slots_handle, pass_e_bumped, filled, hits) = loop {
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
        let cogs = Cogs::create(
            &cog_request,
            &header,
            spec,
            &cache,
            cog_slots as usize,
            maps_d8,
        )?;
        let store_options = StoreOptions {
            initial: Tier::Compressed,
            ..StoreOptions::default()
        };
        let directions = cache.store::<u8>("delineate.direction", store_options);
        let coverage = cache.store::<u8>("delineate.coverage", store_options);
        let filled = (!maps_d8).then(|| dinfinity::Filled::new(spec, &cache, store_options));
        let hits = Mutex::new(ThresholdHits::default());

        let fel_sink = |id: TileId, data: &[f32]| {
            if let Some(out) = &fel_out {
                out.writer.submit_region(spec.rect(id), data)?;
            }
            if let Some(filled) = &filled {
                filled.put(id, data)?;
            }
            cogs.fel.submit_map(id, data, cog::filled_value)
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
        let directions_sink = |id: TileId, data: &[u8]| cogs.p.submit_codes(id, data);
        let p_sink = |id: TileId, data: &[u8]| {
            let rect = spec.rect(id);
            if let Some(out) = &p_out {
                let codes = to_codes(data);
                let result = out.writer.submit_region(rect, &codes);
                give_back(codes);
                result?;
            }
            // Byte-coded directions can stage in the bounded cache while
            // their writer waits for its slot.
            if maps_d8 {
                directions_sink(id, data)?;
            }
            Ok(())
        };
        let pass_e_slot_once = Once::new();
        let pass_e_bumped = AtomicBool::new(false);
        // The primary area: COG, natives, Threshold and StreamNet's samples.
        let ad8_sink = |id: TileId, rect: Rect, data: &[f32]| {
            if pass_e_allows_two {
                pass_e_slot_once.call_once(|| {
                    cogs.slots().add_slots((2 - cog_slots) as usize);
                    pass_e_bumped.store(true, Ordering::Release);
                });
            }
            if maps_d8 {
                cogs.area
                    .submit_map(id, data, |a| cog::accumulation_value(a, factor))?;
            }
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
            let written = src_out
                .as_ref()
                .map_or(Ok(()), |out| out.writer.submit_region(rect, &codes));
            let result = (|| -> tiling::Result<()> {
                written?;
                let count = codes.iter().filter(|&&c| c == 1).count();
                if count == 0 {
                    return Ok(());
                }
                {
                    let mut hits = hits.lock().unwrap_or_else(|p| p.into_inner());
                    hits.count += count as u64;
                    if hits.count > max_samples {
                        return Ok(());
                    }
                }
                // Fetch outside the lock so worker reads stay concurrent.
                let dir = directions.get(id)?.ok_or_else(|| {
                    tiling::Error::Invalid(format!("no directions kept for {id:?}"))
                })?;
                let mut hits = hits.lock().unwrap_or_else(|p| p.into_inner());
                hits.samples
                    .extend(codes.iter().enumerate().filter_map(|(i, &c)| {
                        if c != 1 {
                            return None;
                        }
                        let (x, y) = (rect.x + i % rect.width, rect.y + i / rect.width);
                        Some(SparseSample {
                            cell: y * width + x,
                            elevation: 0.0,
                            area: data[i],
                            outlet_id: None,
                            direction: dir[i],
                        })
                    }));
                Ok(())
            })();
            give_back(codes);
            result?;
            Ok(())
        };
        // The checked area and the DEM's valid cells.
        let edge_sink = |id: TileId, rect: Rect, checked: &[f32], valid_cells: &[u8]| {
            coverage.put_owned(
                id,
                valid_cells
                    .iter()
                    .zip(checked)
                    .map(|(&v, &a)| {
                        if v == 0 {
                            0
                        } else if maps_d8 && a == SCALAR_NODATA {
                            VALID | EDGE
                        } else {
                            VALID
                        }
                    })
                    .collect(),
            )?;
            if let Some(out) = &checked_out {
                out.writer.submit_region(rect, checked)?;
            }
            if maps_d8 {
                let flags: Vec<_> = valid_cells
                    .iter()
                    .zip(checked)
                    .map(|(&valid, &area)| cog::edge_code(valid != 0, area))
                    .collect();
                cogs.edge.submit_codes(id, &flags)?;
            }
            Ok(())
        };
        let sinks = PipelineSinks {
            fel: Some(&fel_sink),
            sd8: sd8_out.is_some().then_some(&sd8_sink as _),
            p: Some(&p_sink),
            ad8: Some(&ad8_sink),
            ad8_nc: None,
            directions: None,
            edge: Some(&edge_sink),
        };
        let outcome = pipeline_tiled_in_with_codes(
            &plan,
            &options,
            &context.spacing,
            &cache,
            &read,
            &sinks,
            Some(&directions),
        )?;
        match outcome {
            PipelineOutcome::Done(stats) => {
                let finishing = context.stages.begin("tiled_pipeline.finish_writers");
                Native::finish(fel_out, "fel")?;
                Native::finish(sd8_out, "sd8")?;
                Native::finish(p_out, "p")?;
                Native::finish(ad8_out, "ad8")?;
                Native::finish(checked_out, "ad8_checked")?;
                Native::finish(src_out, "src")?;
                let cog_slots_handle = cogs.slots();
                let (fel, pending_cogs) = cogs.split();
                finish_cogs([(fel, CogProduct::FilledDem)])?;
                context.stages.end(finishing);
                let hits = hits.into_inner().unwrap_or_else(|p| p.into_inner());
                break (
                    stats,
                    directions,
                    coverage,
                    pending_cogs,
                    cog_slots_handle,
                    pass_e_bumped.load(Ordering::Acquire),
                    filled,
                    hits,
                );
            }
            PipelineOutcome::CrossingDetected => {
                drop((fel_out, sd8_out, p_out, ad8_out, checked_out, src_out, cogs));
                profile::count("pipeline.wavefront_restarts", 1);
                println!("delineate: crossing candidate found; rerunning in wavefront order");
                options.schedule = SteepSchedule::Wavefront;
            }
        }
    };
    let ThresholdHits {
        count: hit_count,
        mut samples,
    } = hits;
    let mut post_e = PostEBudget::new(budget, hard);
    let graph_bytes = hit_count.saturating_mul(STREAM_BYTES_PER_SAMPLE);
    let tile_cells = (tw.min(width) * th.min(height)) as u64;
    let perimeter = 2 * (tw + th) as u64 * spec.tile_count() as u64;
    let native_labels = u64::from(request.natives.is_some()) * 6 * 3 * tile_cells;
    let labels_working = (16 * tile_cells + native_labels) * plan.workers as u64;
    let watershed_base =
        hit_count * 128 + 16 * perimeter + 64 * spec.tile_count() as u64 + labels_working;
    // Pass A–E tile perimeters are now dropped. When the pipeline ran with one
    // COG writer slot to protect the Pass A–E cache and did not already grant a
    // second slot at the start of Pass E, grant it now if two concurrent writers
    // fit strictly within the post-E budget across every remaining stage without
    // triggering a budget raise.
    let rows_per_band = ((16 << 20) / (8 * width))
        .saturating_sub(1)
        .clamp(1, th.min(64));
    let est_band_bytes = (width as u64 * (8 * (rows_per_band as u64 + 1) + 24)) * threads as u64;
    let est_polygon_base =
        plan.cache_bytes + est_band_bytes + (budget / 8).min(64 << 20) + (hit_count * 128);
    let post_e_fits = |slots: u64| {
        let cache_and_cogs = plan.cache_bytes.saturating_add(slots * writer_bytes);
        let stream_need = graph_bytes
            .saturating_mul(2)
            .max(graph_bytes.saturating_add(cache_and_cogs));
        let watershed_need = cache_and_cogs.saturating_add(watershed_base);
        let polygon_need = est_polygon_base.saturating_add(slots * writer_bytes);
        stream_need.max(watershed_need).max(polygon_need) <= post_e.effective
    };
    let active_cog_slots = if pass_e_bumped {
        2
    } else if cog_slots < 2 && post_e_fits(2) {
        cog_slots_handle.add_slots((2 - cog_slots) as usize);
        2
    } else {
        cog_slots
    };
    // Retain the planner's half-budget reservation for the stream graph.
    // Also check the graph against the known cache and live COG buffers.
    let cache_and_cogs = plan.cache_bytes + active_cog_slots * writer_bytes;
    post_e.admit(
        graph_bytes
            .saturating_mul(2)
            .max(graph_bytes.saturating_add(cache_and_cogs)),
        "stream graph",
    )?;
    debug_assert_eq!(hit_count, samples.len() as u64);
    post_e.admit(
        cache_and_cogs + watershed_base,
        "watershed labels and tile perimeters",
    )?;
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
    if let (Some(filled), Some(units)) = (filled, context.dinf_units) {
        dinfinity::write_products(context, &plan, filled, &coverage, &pending_cogs, units)?;
    }

    let stage = context.stages.begin("streamnet.elevations");
    sample_elevations(
        &request.product("filled_dem.tif"),
        width,
        height,
        &mut samples,
    )?;
    context.stages.end(stage);
    let stage = context.stages.begin("streamnet");
    samples.sort_unstable_by_key(|s| s.cell);
    let (links, seeds) = sparse_streamnet(width, height, &samples, context.stream_options(height))?;
    drop(samples);
    context.stages.end(stage);
    let stream_cells = seeds.len();
    context.counts.push(("stream_cells", json!(stream_cells)));
    context.counts.push(("links", json!(links.len())));

    let stage = context.stages.begin("watershed.perimeter");
    let watersheds = Watersheds::solve(spec, &directions, seeds, plan.workers)?;
    context.stages.end(stage);

    let stage = context.stages.begin("watershed.tiles");
    let labels = LabelTiles::new(spec, &directions.cache());
    let w = Native::<i32>::create(
        context,
        "catchment_labels.tif",
        &header,
        &plan,
        f64::from(WATERSHED_NODATA),
    )?;
    let ord = Native::<i16>::create(
        context,
        "original_strahler_order.tif",
        &header,
        &plan,
        f64::from(i16::MIN),
    )?;
    workers::run::<LabelScratch>(plan.workers, spec.tile_count(), |s, index| {
        let id = spec.id_at(index);
        let rect = spec.rect(id);
        directions.get_into(id, &mut s.direction)?;
        directions.remove(id);
        coverage.get_into(id, &mut s.coverage)?;
        coverage.remove(id);
        watersheds.emit(
            id,
            &s.direction,
            &mut s.trace,
            &mut s.labels,
            ord.as_ref().map(|_| &mut s.order),
        );
        if let Some(w) = &w {
            w.writer.submit_region(rect, &s.labels)?;
        }
        if let Some(ord) = &ord {
            ord.writer.submit_region(rect, &s.order)?;
        }
        labels.store(id, &s.labels, &s.coverage)?;
        Ok(0)
    })?;
    drop((directions, coverage, watersheds));
    Native::finish(w, "w")?;
    Native::finish(ord, "ord")?;
    context.stages.end(stage);

    let streams = write_streams(context, info, &links)?;
    drop(links);
    let band_bytes = (width as u64 * (8 * (labels.rows_per_band as u64 + 1) + 24))
        * threads.min(labels.count) as u64;
    let polygon_reserve =
        plan.cache_bytes + band_bytes + (budget / 8).min(64 << 20) + (stream_cells as u64 * 128);
    let active_cog_bytes = active_cog_slots * writer_bytes;
    let mut pending_cogs = Some(pending_cogs);
    // Overlap the remaining background COG writers with polygonization and vector output whenever
    // both reserves fit within the effective post-E budget; otherwise finish COGs first so tight
    // caps never raise unnecessarily.
    let reserve_with_cogs = polygon_reserve.saturating_add(active_cog_bytes);
    let polygon_active_reserve = if reserve_with_cogs <= post_e.effective {
        reserve_with_cogs
    } else {
        let stage = context.stages.begin("finish_cogs");
        finish_cogs(pending_cogs.take().expect("pending cogs"))?;
        context.stages.end(stage);
        polygon_reserve
    };
    let stage = context.stages.begin("polygonize");
    post_e.admit(polygon_active_reserve, "polygonize working bands")?;
    let polygon_budget = polygonize::GraphBudget::new(
        polygon_active_reserve as usize,
        usize::try_from(hard).unwrap_or(usize::MAX),
    );
    let catchments = polygonize::polygonize_bands_budgeted(
        width,
        height,
        labels.count,
        &LabelSource {
            tiles: &labels,
            qa: &qa,
        },
        Some(&polygon_budget),
        |band| labels.rows(band),
    )?;
    post_e.admit(
        polygon_budget.peak_bytes() as u64,
        "catchment boundary graph",
    )?;
    context.memory_budget_raise = post_e.raise_record();
    drop(labels);
    context.stages.end(stage);
    let summary = write_vectors(context, info, &qa, catchments, &streams)?;
    if let Some(pending_cogs) = pending_cogs {
        let stage = context.stages.begin("finish_cogs");
        finish_cogs(pending_cogs)?;
        context.stages.end(stage);
    }
    Ok(summary)
}

/// The filled COG is lossless on every active stream cell. Read only its
/// blocks that contain Threshold hits, once per block, after it finishes.
fn sample_elevations(
    path: &std::path::Path,
    width: usize,
    height: usize,
    samples: &mut [SparseSample],
) -> Result<()> {
    if samples.is_empty() {
        return Ok(());
    }
    let spec = TileSpec::new(width, height, cog::COG_BLOCK, cog::COG_BLOCK)?;
    let tile = |s: &SparseSample| spec.tile_of(s.cell % width, s.cell / width);
    samples.sort_unstable_by_key(|s| spec.index(tile(s)));
    let mut raster = Raster::open(&path.to_string_lossy())?;
    let reader = raster.tile_reader()?;
    samples
        .par_chunk_by_mut(|a, b| tile(a) == tile(b))
        .try_for_each_init(Vec::new, |z, chunk| {
            let rect = spec.rect(tile(&chunk[0]));
            z.resize(rect.cells(), 0.0f32);
            reader.samples(rect, z, |value| value as f32)?;
            for sample in chunk {
                let (x, y) = (sample.cell % width, sample.cell / width);
                sample.elevation = z[(y - rect.y) * rect.width + x - rect.x];
            }
            Ok::<(), tiling::Error>(())
        })?;
    Ok(())
}

#[derive(Default)]
struct LabelScratch {
    direction: Vec<u8>,
    coverage: Vec<u8>,
    trace: Vec<i64>,
    labels: Vec<i32>,
    order: Vec<i16>,
}

#[cfg(test)]
mod tests {
    use super::PostEBudget;

    #[test]
    fn post_e_admission_raises_only_as_needed_and_stops_at_ceiling() {
        let mut budget = PostEBudget::new(100, 150);
        budget.admit(100, "stream graph").unwrap();
        assert!(budget.raise_record().is_none());
        budget.admit(125, "stream graph").unwrap();
        budget.admit(110, "watershed labels").unwrap();
        let record = budget.raise_record().unwrap();
        assert_eq!(record["requested_bytes"], 100);
        assert_eq!(record["effective_bytes"], 125);
        assert_eq!(record["reason"], "stream graph");
        budget.admit(150, "catchment boundary graph").unwrap();
        let error = budget.admit(151, "catchment boundary graph").unwrap_err();
        assert!(error.to_string().contains("151 bytes"));
        assert!(error.to_string().contains("--max-memory-hard (150 bytes)"));
    }
}
