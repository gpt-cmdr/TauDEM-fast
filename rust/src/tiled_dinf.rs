// SPDX-License-Identifier: GPL-3.0-only
//! Standalone tiled D-infinity commands.

use std::collections::HashMap;
use std::time::Instant;

use taudem_fast::area_tiled::AreaOptions;
use taudem_fast::areadinf_tiled::{area_dinf_tiled, area_dinf_tiled_geodesic, geodesic_bytes};
use taudem_fast::dinf_tiled::{dinf_flow_tiled, perimeter_bytes};
use taudem_fast::pipeline_tiled::plan;
use taudem_fast::tiling::{
    BorderTable, ExecutionOptions, StoreOptions, Tier, TileCache, TileSpec, TileStore, workers,
};
use taudem_fast::{ANGLE_NODATA, SCALAR_NODATA};

use crate::Timings;
use crate::io::{Raster, Result, band_bytes, sca_warning, tile_writer};

fn load(
    raster: &mut Raster,
    spec: TileSpec,
    threads: usize,
    store: &TileStore<f32>,
    borders: Option<&BorderTable<f32>>,
) -> Result<()> {
    let reader = raster.tile_reader()?;
    workers::run::<()>(threads, spec.tile_count(), |_, index| {
        let id = spec.id_at(index);
        let window = spec.halo(id, 0);
        let mut values = vec![0.0; window.core.cells()];
        reader.halo(&window, &mut values)?;
        if let Some(border) = borders {
            border.set_from_tile(id, &values)?;
        }
        store.put_owned(id, values)?;
        Ok(0)
    })?;
    Ok(())
}

pub fn run(
    command: &str,
    flags: &HashMap<&str, &str>,
    execution: &ExecutionOptions,
    timing: &mut Timings,
) -> Result<u64> {
    let start = Instant::now();
    let flow = command == "dinfflowdir";
    let mut raster = Raster::open(flags[if flow { "-fel" } else { "-ang" }])?;
    let mut weights = flags
        .get("-wg")
        .map(|path| Raster::open(path))
        .transpose()?;
    if let Some(weights) = &weights {
        raster.check_grid_spacing(weights, "AreaDinf weights")?;
    }
    let (width, height) = raster.dimensions();
    let nodata = raster.nodata();
    let spacing = raster.spacing()?;
    let cells = if flow || weights.is_some() {
        None
    } else {
        raster.area_cells(flags.contains_key("--geodesic-area"), sca_warning)?
    };
    let header = raster.header.clone();
    let check = !flags.contains_key("-nc");
    let area = AreaOptions::new(check);
    let outputs = if flow || flags.contains_key("--sca-nc") {
        2
    } else {
        1
    };
    let layout = |execution: &ExecutionOptions| {
        plan(
            width,
            height,
            execution,
            raster.block_size(),
            workers::threads(),
            &area,
            outputs,
        )
    };
    let reserve = |spec: TileSpec| {
        let (w, h) = spec.tile_size();
        let read = weights.as_ref().map_or(0, |wgt| band_bytes(wgt, w, h));
        let wide = if cells.is_some() {
            geodesic_bytes(spec, workers::threads())
        } else {
            0
        };
        perimeter_bytes(spec) + wide + band_bytes(&raster, w, h).max(read)
    };
    let budget = execution.memory_budget();
    let reduced = ExecutionOptions {
        max_memory: Some(
            budget
                .checked_sub(reserve(layout(execution)?.spec))
                .ok_or("--max-memory is too small for D-infinity perimeter and reader buffers")?,
        ),
        ..execution.clone()
    };
    let plan = layout(&reduced)?;
    let spec = plan.spec;
    let committed = plan.writer_bytes
        + plan.reserve_bytes
        + plan.perimeter_bytes
        + plan.workers as u64 * plan.worker_bytes
        + reserve(spec);
    let cache_bytes = plan.cache_bytes.min(
        budget
            .checked_sub(committed)
            .ok_or("--max-memory is too small for the D-infinity tile plan")?,
    );
    let cache = TileCache::new(execution.cache_config(cache_bytes));
    let options = StoreOptions {
        initial: Tier::Compressed,
        ..StoreOptions::default()
    };
    let input = cache.store("dinf.input", options);
    let borders = BorderTable::new(spec, nodata);
    load(&mut raster, spec, plan.workers, &input, Some(&borders))?;
    let weighting = weights
        .as_mut()
        .map(|raster| {
            let store = cache.store("areadinf.weights", options);
            load(raster, spec, plan.workers, &store, None)?;
            Ok::<_, Box<dyn std::error::Error>>(store)
        })
        .transpose()?;
    drop((raster, weights));
    timing.read = start.elapsed();

    let writer = |flag, nodata| {
        tile_writer::<f32>(
            flags[flag],
            &header,
            &spec,
            f64::from(nodata),
            2 * plan.workers,
        )
    };
    let start = Instant::now();
    if flow {
        let slope = writer("-slp", SCALAR_NODATA)?;
        let submit = |id, values: &[f32]| slope.submit_region(spec.rect(id), values);
        let (angles, _) = dinf_flow_tiled(
            spec,
            plan.workers,
            &spacing,
            nodata,
            input,
            borders,
            Some(&submit),
        )?;
        timing.stage("DinfFlowDir", start);
        let start = Instant::now();
        let out = writer("-ang", ANGLE_NODATA)?;
        for id in spec.row_major() {
            let values = angles
                .take(id)?
                .ok_or_else(|| format!("missing angle tile {id:?}"))?;
            out.submit_region(spec.rect(id), &values)?;
        }
        slope.finish()?.record_profile("dinf_slope");
        out.finish()?.record_profile("dinf_angle");
        timing.write = start.elapsed();
    } else {
        let take: Box<dyn Fn(_) -> _> = if let Some(cells) = &cells {
            // Its angles, still in `input`, give the width across the flow.
            let areas = area_dinf_tiled_geodesic(
                spec,
                plan.workers,
                &spacing,
                cells,
                &input,
                &borders,
                nodata,
            )?;
            Box::new(move |id| areas.take(id))
        } else {
            let areas = area_dinf_tiled(
                spec,
                plan.workers,
                &spacing,
                &input,
                &borders,
                nodata,
                weighting.as_ref(),
            )?;
            input.clear();
            Box::new(move |id| areas.take(id))
        };
        drop((borders, weighting));
        timing.stage("AreaDinf", start);
        let start = Instant::now();
        let out = writer("-sca", SCALAR_NODATA)?;
        let unchecked = flags
            .contains_key("--sca-nc")
            .then(|| writer("--sca-nc", SCALAR_NODATA))
            .transpose()?;
        for id in spec.row_major() {
            let (raw, checked) = take(id)?;
            out.submit_region(spec.rect(id), if check { &checked } else { &raw })?;
            if let Some(out) = &unchecked {
                out.submit_region(spec.rect(id), &raw)?;
            }
        }
        out.finish()?.record_profile("dinf_area");
        if let Some(unchecked) = unchecked {
            unchecked.finish()?.record_profile("dinf_area_unchecked");
        }
        timing.write = start.elapsed();
    }
    cache.stats().record_profile();
    Ok(spec.cells())
}
