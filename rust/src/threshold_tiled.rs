// SPDX-License-Identifier: GPL-3.0-only

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use taudem_fast::profile;
use taudem_fast::threshold::{STREAM_NODATA, threshold};
use taudem_fast::tiling::{ExecutionOptions, TileSpec, auto_tile_size, workers};

use crate::io::{Raster, Result, tile_writer};

pub struct Run {
    pub read: Duration,
    pub compute: Duration,
    pub write: Duration,
}

pub fn run(
    raster: &mut Raster,
    mut mask: Option<Raster>,
    path: &str,
    cutoff: f32,
    execution: &ExecutionOptions,
) -> Result<Run> {
    let (width, height) = raster.dimensions();
    let budget = execution.memory_budget();
    let threads = workers::threads();
    let mut side = execution
        .tile_size
        .unwrap_or_else(|| auto_tile_size(width as u64 * height as u64, budget));
    // Input and output buffers: f32 SSA, optional f32 mask, i16 result,
    // and at most one native sample window being converted.
    let bytes_per_cell = if mask.is_some() { 18 } else { 14 };
    let worker_budget = budget / 2;
    let (spec, count) = loop {
        let spec = TileSpec::new(width, height, side, side)?;
        let (tw, th) = spec.tile_size();
        let bytes = tw as u64 * th as u64 * bytes_per_cell;
        let count = threads.min(spec.tile_count());
        let fits = (worker_budget / bytes).max(1) as usize;
        if fits >= count || execution.tile_size.is_some() || side <= 256 {
            break (spec, count.min(fits));
        }
        side /= 2;
    };
    let nd = raster.nodata();
    let writer = tile_writer::<i16>(
        path,
        &raster.header,
        &spec,
        f64::from(STREAM_NODATA),
        2 * count,
    )?;
    let reader = raster.tile_reader()?;
    let mask = mask.as_mut().map(Raster::tile_reader).transpose()?;
    let read_ns = AtomicU64::new(0);
    let start = Instant::now();
    let span = profile::span("threshold");
    let mut buffers = vec![(Vec::new(), Vec::new(), Vec::new()); count];
    workers::run_with(
        &mut buffers,
        spec.tile_count(),
        |(ssa, raw_mask, src), index| {
            let rect = spec.rect(spec.id_at(index));
            let start = Instant::now();
            ssa.resize(rect.cells(), 0.0);
            reader.samples(rect, ssa, |v| v as f32)?;
            let mask = if let Some(reader) = &mask {
                raw_mask.resize(rect.cells(), 0.0);
                reader.samples(rect, raw_mask, |v| v as f32)?;
                Some(raw_mask.as_slice())
            } else {
                None
            };
            read_ns.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
            src.resize(rect.cells(), 0);
            threshold(ssa, nd, cutoff, mask, src);
            writer.submit_region(rect, src)?;
            Ok(0)
        },
    )?;
    drop(span);
    let elapsed = start.elapsed();
    let read = Duration::from_nanos(read_ns.load(Relaxed) / count as u64).min(elapsed);
    let start = Instant::now();
    writer.finish()?.record_profile("src");
    Ok(Run {
        read,
        compute: elapsed.saturating_sub(read),
        write: start.elapsed(),
    })
}
