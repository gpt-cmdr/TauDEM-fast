// SPDX-License-Identifier: GPL-3.0-only

use taudem_fast::areadinf_tiled::area_dinf_tiled;
use taudem_fast::cog::{self, CogProduct, CogTiles};
use taudem_fast::dinf_tiled::dinf_flow_tiled;
use taudem_fast::pipeline_tiled::PipelinePlan;
use taudem_fast::tiling::{
    self, BorderTable, StoreOptions, TileCache, TileId, TileSpec, TileStore,
};
use taudem_fast::{ANGLE_NODATA, FEL_NODATA, SCALAR_NODATA};

use super::{EDGE, Native, VALID};
use crate::delineate::{Context, DINF_NATIVES, DinfUnits, angle_value};
use crate::io::Result;

pub(super) struct Filled {
    surface: TileStore<f32>,
    border: BorderTable<f32>,
}

impl Filled {
    pub(super) fn new(spec: TileSpec, cache: &TileCache, options: StoreOptions) -> Self {
        Self {
            surface: cache.store("delineate.dinf.filled", options),
            border: BorderTable::new(spec, FEL_NODATA),
        }
    }

    pub(super) fn put(&self, id: TileId, values: &[f32]) -> tiling::Result<()> {
        self.border.set_from_tile(id, values)?;
        self.surface.put(id, values)
    }
}

pub(super) fn write_products(
    context: &mut Context<'_>,
    plan: &PipelinePlan,
    filled: Filled,
    coverage: &TileStore<u8>,
    cogs: &[(CogTiles, CogProduct); 3],
    units: DinfUnits,
) -> Result<()> {
    let [(direction_cog, _), (area_cog, _), (edge_cog, _)] = cogs;
    let [angle_name, slope_name, area_name, checked_name] = DINF_NATIVES;
    let spec = plan.spec;
    let header = context.header.clone();
    let stage = context.stages.begin("dinfflowdir.tiled");
    let slope =
        Native::<f32>::create(context, slope_name, &header, plan, f64::from(SCALAR_NODATA))?;
    let write_slope = |id, values: &[f32]| {
        slope
            .as_ref()
            .expect("slope requested")
            .writer
            .submit_region(spec.rect(id), values)
    };
    let (angles, directions) = dinf_flow_tiled(
        spec,
        plan.workers,
        &context.spacing,
        FEL_NODATA,
        filled.surface,
        filled.border,
        slope.is_some().then_some(&write_slope as _),
    )?;
    Native::finish(slope, "dinf_slope")?;
    context.stages.end(stage);
    let stage = context.stages.begin("areadinf.tiled");
    let areas = area_dinf_tiled(
        spec,
        plan.workers,
        &context.spacing,
        &angles,
        &directions,
        ANGLE_NODATA,
        None,
    )?;
    drop(directions);
    context.stages.end(stage);

    let stage = context.stages.begin("write.dinfinity.tiled");
    let angle_out =
        Native::<f32>::create(context, angle_name, &header, plan, f64::from(ANGLE_NODATA))?;
    let area_out =
        Native::<f32>::create(context, area_name, &header, plan, f64::from(SCALAR_NODATA))?;
    let checked_out = Native::<f32>::create(
        context,
        checked_name,
        &header,
        plan,
        f64::from(SCALAR_NODATA),
    )?;
    for id in spec.row_major() {
        let rect = spec.rect(id);
        let missing = || format!("missing D-infinity input tile {id:?}");
        let angle = angles.take(id)?.ok_or_else(missing)?;
        if let Some(out) = &angle_out {
            out.writer.submit_region(rect, &angle)?;
        }
        direction_cog.submit_map(id, &angle, angle_value)?;
        let (unchecked, checked) = areas.take(id)?;
        let primary = if context.request.edge_check {
            &checked
        } else {
            &unchecked
        };
        if let Some(out) = &area_out {
            out.writer.submit_region(rect, primary)?;
        }
        if let Some(out) = &checked_out {
            out.writer.submit_region(rect, &checked)?;
        }
        area_cog.submit_map(id, primary, |a| units.accumulation(a))?;
        let mut valid = coverage.take(id)?.ok_or_else(missing)?;
        let flags: Vec<_> = valid
            .iter_mut()
            .zip(checked)
            .map(|(v, a)| {
                let is_valid = *v & VALID != 0;
                if is_valid && a == SCALAR_NODATA {
                    *v |= EDGE;
                }
                cog::edge_code(is_valid, a)
            })
            .collect();
        edge_cog.submit_codes(id, &flags)?;
        coverage.put_owned(id, valid)?;
    }
    Native::finish(angle_out, "dinf_angle")?;
    Native::finish(area_out, "dinf_area")?;
    Native::finish(checked_out, "dinf_area_checked")?;
    context.stages.end(stage);
    Ok(())
}
