// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast polygonize` and `taudem-fast edge-qa`: the catchment, stream and
//! outlet GeoParquet files and the coverage QA that fim-commander's
//! `read_taudem_outputs`, `delineation_edge_qa` and `write_delineation_artifacts`
//! produce from TauDEM outputs, in one pass over row bands.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use rayon::prelude::*;
use serde_json::{Value, json};
use taudem_fast::aoi::{AoiMask, MapPolygon};
use taudem_fast::areal_scale::require_area_true;
use taudem_fast::polygonize::{self, BACKGROUND, Catchment, LabelRows};
use taudem_fast::tiling::Rect;
use terrio::arrow::arrow_array::{
    ArrayRef, BinaryArray, BooleanArray, Float64Array, Int32Array, Int64Array, RecordBatch,
    StringArray,
};
use terrio::arrow::arrow_schema::{Field, Schema};
use terrio::crs::SpatialRef;
use terrio::geoparquet::{
    ArrowLayer, BboxCovering, ColumnStatistics, GeoParquetWriteOptions, write_arrow_layers_to_path,
};
use terrio::{DataType, FieldType, FieldValue, Geometry, Layer, VectorOpenOptions, open_vector};

use crate::io::{Raster, Result, TileReader};

pub const HELP: &str = "\
taudem-fast polygonize -w LABELS -fel FILLED -checked CHECKED_AREA -net STREAMS.shp -o DIR
                         [--parent-domain POLYGONS [--subject-area POLYGONS]]
                         [--no-edge-check] [--flow-direction-method d8|dinfinity]
                         [--subcatchments PATH] [--streams PATH] [--outlets PATH] [--qa PATH]
                         [--band-rows ROWS]
taudem-fast edge-qa    -fel FILLED -checked CHECKED_AREA -qa QA.json
                         [--parent-domain POLYGONS [--subject-area POLYGONS]] [--no-edge-check]

polygonize writes DIR/subcatchments.geoparquet, DIR/streams.geoparquet,
DIR/outlets.geoparquet and DIR/qa.json as fim-commander's
write_delineation_artifacts writes them: catchments are the 4-connected
regions of each label among valid DEM cells, dissolved by label; edge
contamination is valid DEM where CHECKED_AREA is nodata. Catchment areas need
a projected CRS whose planar areas are within 2% of the area on the ground.
edge-qa writes only the coverage metrics of delineation_edge_qa, which have no
areas, so any projected CRS will do. Area-of-interest polygons
(GeoParquet, GeoJSON or shapefile) must already be in the DEM's CRS; cells
they touch count (all_touched).";

const SQFT_PER_SQMI: f64 = 5280.0 * 5280.0;

/// Parsed `--flag value` options.
struct Options {
    values: HashMap<String, String>,
}

impl Options {
    fn parse(args: &[String], valued: &[&str], switches: &[&str]) -> Result<Self> {
        let mut values = HashMap::new();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let value = if switches.contains(&flag.as_str()) {
                String::new()
            } else if valued.contains(&flag.as_str()) {
                it.next()
                    .ok_or_else(|| format!("{flag} requires a value"))?
                    .clone()
            } else {
                return Err(format!("unknown option {flag}\n{HELP}").into());
            };
            if values.insert(flag.clone(), value).is_some() {
                return Err(format!("duplicate option {flag}").into());
            }
        }
        Ok(Self { values })
    }

    fn get(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    fn required(&self, flag: &str) -> Result<&str> {
        self.get(flag)
            .ok_or_else(|| format!("{flag} is required\n{HELP}").into())
    }

    fn has(&self, flag: &str) -> bool {
        self.values.contains_key(flag)
    }
}

/// rasterio's `read(masked=True)` mask: GDAL's nodata mask band.
#[derive(Clone, Copy)]
struct Nodata {
    value: Option<f64>,
    dtype: DataType,
}

impl Nodata {
    fn of(raster: &Raster) -> Self {
        Self {
            value: raster.nodata_value(),
            dtype: raster.data_type(),
        }
    }

    #[inline]
    fn masked(self, v: f64) -> bool {
        let Some(nd) = self.value else { return false };
        // GDAL's ARE_REAL_EQUAL, in the band's floating type.
        match self.dtype {
            DataType::F32 => {
                let (a, b) = (v as f32, nd as f32);
                if b.is_nan() {
                    a.is_nan()
                } else {
                    a == b || (a - b).abs() < f32::EPSILON * (a + b).abs() * 2.0
                }
            }
            DataType::F64 => {
                if nd.is_nan() {
                    v.is_nan()
                } else {
                    v == nd || (v - nd).abs() < f64::from(f32::EPSILON) * (v + nd).abs() * 2.0
                }
            }
            _ => v == nd,
        }
    }
}

#[derive(Default)]
struct Counts {
    cells: AtomicU64,
    valid: AtomicU64,
    nodata: AtomicU64,
    edge: AtomicU64,
}

impl Counts {
    fn json(&self) -> Value {
        json!({
            "cells": self.cells.load(Relaxed),
            "valid_dem_cells": self.valid.load(Relaxed),
            "nodata_cells": self.nodata.load(Relaxed),
            "edge_contaminated_cells": self.edge.load(Relaxed),
        })
    }
}

/// Coverage QA accumulated over the bands.
#[derive(Default)]
pub(crate) struct Qa {
    /// The parent and (when given) subject masks; none for whole-grid checking.
    masks: Option<(AoiMask, Option<AoiMask>)>,
    parent: Counts,
    subject: Counts,
    aoi_edge: AtomicU64,
    aoi_nodata: AtomicU64,
    edge: AtomicU64,
    valid: AtomicU64,
    halo_edge: AtomicU64,
}

impl Qa {
    pub(crate) fn add(&self, width: usize, row: usize, valid: &[bool], edge: &[bool]) {
        let rows = valid.len() / width;
        let n = valid.len() as u64;
        let valid_cells = valid.iter().filter(|&&v| v).count() as u64;
        let edge_cells = edge.iter().filter(|&&v| v).count() as u64;
        self.valid.fetch_add(valid_cells, Relaxed);
        self.edge.fetch_add(edge_cells, Relaxed);
        let Some((parent, subject)) = &self.masks else {
            return;
        };
        let mut p = vec![false; valid.len()];
        parent.burn(row, rows, &mut p);
        let s = subject.as_ref().map(|subject| {
            let mut s = vec![false; valid.len()];
            subject.burn(row, rows, &mut s);
            s
        });
        let count = |mask: &[bool], counts: &Counts| {
            let (mut cells, mut v, mut e) = (0u64, 0u64, 0u64);
            for i in 0..mask.len() {
                if mask[i] {
                    cells += 1;
                    v += u64::from(valid[i]);
                    e += u64::from(edge[i]);
                }
            }
            counts.cells.fetch_add(cells, Relaxed);
            counts.valid.fetch_add(v, Relaxed);
            counts.nodata.fetch_add(cells - v, Relaxed);
            counts.edge.fetch_add(e, Relaxed);
        };
        count(&p, &self.parent);
        count(s.as_deref().unwrap_or(&p), &self.subject);
        let (mut aoi_edge, mut aoi_nodata, mut halo) = (0u64, 0u64, 0u64);
        for i in 0..p.len() {
            let aoi = p[i] || s.as_ref().is_some_and(|s| s[i]);
            if aoi {
                aoi_edge += u64::from(edge[i]);
                aoi_nodata += u64::from(!valid[i]);
            } else {
                halo += u64::from(edge[i]);
            }
        }
        debug_assert!(n >= aoi_nodata);
        self.aoi_edge.fetch_add(aoi_edge, Relaxed);
        self.aoi_nodata.fetch_add(aoi_nodata, Relaxed);
        self.halo_edge.fetch_add(halo, Relaxed);
    }

    /// `delineation_edge_qa`'s result.
    pub(crate) fn summary(&self, cells: u64, edge_check: bool) -> Result<Value> {
        let valid = self.valid.load(Relaxed);
        let edge = self.edge.load(Relaxed);
        let (metrics, aoi_edge, aoi_nodata, halo, parent) = match &self.masks {
            None => {
                let whole = json!({
                    "cells": cells,
                    "valid_dem_cells": valid,
                    "nodata_cells": cells - valid,
                    "edge_contaminated_cells": edge,
                });
                (
                    json!({ "whole_grid": whole }),
                    edge,
                    cells - valid,
                    0,
                    false,
                )
            }
            Some((_, subject)) => {
                for (name, counts) in [
                    ("parent_mesh", &self.parent),
                    ("subject_area", &self.subject),
                ] {
                    if name == "subject_area" && subject.is_none() {
                        continue;
                    }
                    if counts.cells.load(Relaxed) == 0 {
                        return Err(format!(
                            "INPUT_ARTIFACT_INVALID: {name} touches no terrain cells"
                        )
                        .into());
                    }
                }
                (
                    json!({ "parent_mesh": self.parent.json(), "subject_area": self.subject.json() }),
                    self.aoi_edge.load(Relaxed),
                    self.aoi_nodata.load(Relaxed),
                    self.halo_edge.load(Relaxed),
                    true,
                )
            }
        };
        let passed = edge_check && aoi_edge == 0 && aoi_nodata == 0;
        let subject_default = parent && self.masks.as_ref().is_some_and(|(_, s)| s.is_none());
        Ok(json!({
            "qa_status": if passed { "pass" } else { "unverified" },
            "message": if passed {
                "Contributing drainage coverage verified inside all requested areas of interest."
            } else {
                "Contributing drainage coverage is unverified inside an area of interest."
            },
            "edge_contamination_check": edge_check,
            "edge_contamination_scope": if parent { "parent_mesh_and_subject_area" } else { "whole_grid" },
            "subject_area_defaults_to_parent_mesh": subject_default,
            "area_of_interest_rasterization": "all_touched",
            "areas_of_interest": metrics,
            "area_of_interest_edge_contaminated_cells": aoi_edge,
            "area_of_interest_nodata_cells": aoi_nodata,
            "edge_contaminated_cells": edge,
            "halo_edge_contaminated_cells": halo,
            "valid_dem_cells": valid,
        }))
    }
}

/// Masked label, validity and edge rows read from the rasters, band by band.
struct Source<'a> {
    width: usize,
    fel: TileReader<'a>,
    fel_nodata: Nodata,
    checked: TileReader<'a>,
    checked_nodata: Nodata,
    labels: Option<(TileReader<'a>, Nodata)>,
    qa: &'a Qa,
}

impl LabelRows for Source<'_> {
    fn read(
        &self,
        row: usize,
        rows: usize,
        halo_rows: usize,
        labels: &mut [i32],
        edge: &mut [bool],
    ) -> std::result::Result<(), String> {
        let rect = Rect::new(0, row, self.width, rows);
        let mut values = vec![0.0f64; rect.cells()];
        self.fel
            .samples(rect, &mut values, |z| z)
            .map_err(|e| e.to_string())?;
        let valid: Vec<bool> = values.iter().map(|&z| !self.fel_nodata.masked(z)).collect();
        self.checked
            .samples(rect, &mut values, |z| z)
            .map_err(|e| e.to_string())?;
        for ((e, &v), &z) in edge.iter_mut().zip(&valid).zip(&values) {
            *e = v && self.checked_nodata.masked(z);
        }
        match &self.labels {
            Some((reader, nodata)) => {
                reader
                    .samples(rect, &mut values, |z| z)
                    .map_err(|e| e.to_string())?;
                for ((label, &v), &z) in labels.iter_mut().zip(&valid).zip(&values) {
                    // read_taudem_outputs: valid DEM, unmasked and >= 0, as int32.
                    *label = if v && !nodata.masked(z) && z >= 0.0 {
                        z as i32
                    } else {
                        BACKGROUND
                    };
                }
            }
            None => labels.fill(BACKGROUND),
        }
        let own = halo_rows * self.width;
        self.qa
            .add(self.width, row + halo_rows, &valid[own..], &edge[own..]);
        Ok(())
    }
}

/// The DEM grid's georeferencing, checked as `read_taudem_outputs` checks it.
pub(crate) struct GridInfo {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) gt: [f64; 6],
    pub(crate) crs: SpatialRef,
    pub(crate) ft_per_unit: f64,
}

/// The CRS's metres per unit as fim-commander reads it: rasterio's
/// `linear_units_factor` gives PROJ's US survey foot, 0.30480060960121924 m,
/// where the WKT holds 0.304800609601219. Catchment `area_sqmi` uses it.
fn exact_unit(metres: f64) -> f64 {
    let us_foot = taudem_fast::cog::US_SURVEY_FOOT_METRES;
    if (metres - us_foot).abs() < 1e-14 {
        us_foot
    } else {
        metres
    }
}

pub(crate) fn grid_info(fel: &Raster) -> Result<GridInfo> {
    let (width, height) = fel.dimensions();
    let gt = fel.geo_transform();
    let crs = fel.crs();
    if crs.is_unknown() || crs.is_geographic() || crs.is_geocentric() {
        return Err("CRS_OR_UNITS_UNVERIFIED: projected CRS required".into());
    }
    let metres_per_unit = crs
        .projection_params()
        .map(|p| exact_unit(p.to_meter))
        .filter(|m| m.is_finite() && *m > 0.0)
        .ok_or("CRS_OR_UNITS_UNVERIFIED: projected CRS required")?;
    let (a, e) = (gt[1].abs(), gt[5].abs());
    if gt[2] != 0.0 || gt[4] != 0.0 || (a - e).abs() > 1e-8 * a.max(e) {
        return Err("CRS_OR_UNITS_UNVERIFIED: square north-up grid required".into());
    }
    Ok(GridInfo {
        width,
        height,
        gt,
        crs,
        ft_per_unit: metres_per_unit / 0.3048,
    })
}

/// [`grid_info`] for products that hold areas: the CRS must also preserve area
/// on the grid. `edge-qa` counts cells and does not need that.
pub(crate) fn area_grid_info(fel: &Raster) -> Result<GridInfo> {
    let grid = grid_info(fel)?;
    require_area_true(grid.gt, (grid.width, grid.height), &grid.crs)?;
    Ok(grid)
}

fn check_grid(grid: &GridInfo, raster: &Raster, name: &str) -> Result<()> {
    if raster.dimensions() != (grid.width, grid.height)
        || raster.geo_transform() != grid.gt
        || !raster.crs().same_as(&grid.crs)
    {
        return Err(format!("INPUT_ARTIFACT_INVALID: grid mismatch in {name}").into());
    }
    Ok(())
}

/// Reads area-of-interest polygons, checked as `delineation_edge_qa` checks them.
fn aoi_mask(path: &str, name: &str, grid: &GridInfo) -> Result<AoiMask> {
    let invalid = || format!("INPUT_ARTIFACT_INVALID: {name} requires nonempty CRS polygons");
    let dataset = open_vector(path, &VectorOpenOptions::default())
        .map_err(|e| format!("reading {path}: {e}"))?;
    let mut polygons: Vec<MapPolygon> = Vec::new();
    let [g0, g1, _, g3, _, g5] = grid.gt;
    let (x0, x1) = (
        g0.min(g0 + grid.width as f64 * g1),
        g0.max(g0 + grid.width as f64 * g1),
    );
    let (y0, y1) = (
        g3.min(g3 + grid.height as f64 * g5),
        g3.max(g3 + grid.height as f64 * g5),
    );
    let mut features = 0;
    for layer in &dataset.layers {
        let crs = SpatialRef::from_layer(layer);
        if crs.is_unknown() {
            return Err(invalid().into());
        }
        if !crs.same_as(&grid.crs) {
            return Err(format!(
                "INPUT_ARTIFACT_INVALID: {name} must be in the terrain CRS; reproject it first"
            )
            .into());
        }
        for feature in &layer.features {
            features += 1;
            let parts: Vec<MapPolygon> = match &feature.geometry {
                Some(Geometry::Polygon {
                    exterior,
                    interiors,
                }) => vec![
                    std::iter::once(exterior)
                        .chain(interiors)
                        .map(|r| r.0.iter().map(|c| (c.x, c.y)).collect())
                        .collect(),
                ],
                Some(Geometry::MultiPolygon(parts)) => parts
                    .iter()
                    .map(|(e, h)| {
                        std::iter::once(e)
                            .chain(h)
                            .map(|r| r.0.iter().map(|c| (c.x, c.y)).collect())
                            .collect()
                    })
                    .collect(),
                _ => {
                    return Err(
                        format!("INPUT_ARTIFACT_INVALID: {name} requires valid polygons").into(),
                    );
                }
            };
            if parts
                .iter()
                .all(|p: &MapPolygon| p.first().is_none_or(Vec::is_empty))
            {
                return Err(
                    format!("INPUT_ARTIFACT_INVALID: {name} requires valid polygons").into(),
                );
            }
            for &(x, y) in parts.iter().flatten().flatten() {
                if !(x >= x0 && x <= x1 && y >= y0 && y <= y1) {
                    return Err(format!(
                        "INPUT_ARTIFACT_INVALID: {name} extends outside the terrain grid"
                    )
                    .into());
                }
            }
            polygons.extend(parts);
        }
    }
    if features == 0 {
        return Err(invalid().into());
    }
    Ok(AoiMask::new(&polygons, grid.gt, grid.width, grid.height)?)
}

fn qa_from_options(options: &Options, grid: &GridInfo) -> Result<Qa> {
    qa_masks(
        options.get("--parent-domain"),
        options.get("--subject-area"),
        grid,
    )
}

/// Coverage QA over the parent and subject polygons at these paths, checked
/// as `delineation_edge_qa` checks them; whole-grid without a parent.
pub(crate) fn qa_masks(parent: Option<&str>, subject: Option<&str>, grid: &GridInfo) -> Result<Qa> {
    let masks = match (parent, subject) {
        (None, Some(_)) => {
            return Err("INPUT_ARTIFACT_INVALID: subject_area requires parent_domain".into());
        }
        (None, None) => None,
        (Some(p), s) => Some((
            aoi_mask(p, "parent_mesh", grid)?,
            s.map(|s| aoi_mask(s, "subject_area", grid)).transpose()?,
        )),
    };
    Ok(Qa {
        masks,
        ..Qa::default()
    })
}

/// A stream link table read from `streams.shp`.
pub(crate) struct Streams {
    layer: Layer,
    /// The `crs` its GeoParquet metadata records.
    crs: Value,
    /// The renamed columns' source field indexes: id, downstream id, order.
    id_field: usize,
    ds_field: usize,
    order_field: usize,
    id: Vec<i64>,
    ds: Vec<i64>,
    order: Vec<i64>,
}

fn integer(value: &FieldValue, name: &str) -> Result<i64> {
    match value {
        FieldValue::Integer(v) => Ok(*v),
        FieldValue::Float(v) if v.is_finite() => Ok(*v as i64),
        _ => Err(format!("INPUT_ARTIFACT_INVALID: stream field {name} must hold integers").into()),
    }
}

pub(crate) fn read_streams(path: &str, grid: &GridInfo) -> Result<Streams> {
    let mut dataset = open_vector(path, &VectorOpenOptions::default())
        .map_err(|e| format!("reading {path}: {e}"))?;
    if dataset.layers.len() != 1 {
        return Err(format!("{path} must hold one layer").into());
    }
    let layer = dataset.layers.remove(0);
    if !SpatialRef::from_layer(&layer).same_as(&grid.crs) {
        return Err("INPUT_ARTIFACT_INVALID: streams CRS mismatch".into());
    }
    let fields = layer.schema.fields();
    let find = |upper: &str| fields.iter().position(|f| f.name.to_uppercase() == upper);
    let missing = || "INPUT_ARTIFACT_INVALID: stream link/order fields missing".to_string();
    let id_field = find("LINKNO").ok_or_else(missing)?;
    let ds_field = find("DSLINKNO").ok_or_else(missing)?;
    // Native TauDEM 5.5 writes strmOrder; compatibility shapefiles use ORDER.
    let (strm, ord) = (find("STRMORDER"), find("ORDER"));
    let order_field = strm.or(ord).ok_or_else(missing)?;
    let column = |i: usize| -> Result<Vec<i64>> {
        layer
            .features
            .iter()
            .map(|f| integer(&f.attributes[i], &fields[i].name))
            .collect()
    };
    let (id, ds, order) = (column(id_field)?, column(ds_field)?, column(order_field)?);
    if let (Some(s), Some(o)) = (strm, ord)
        && layer
            .features
            .iter()
            .any(|f| f.attributes[s] != f.attributes[o])
    {
        return Err("INPUT_ARTIFACT_INVALID: conflicting stream order fields".into());
    }
    let mut seen = std::collections::HashSet::with_capacity(id.len());
    if !id.iter().all(|v| seen.insert(*v)) {
        return Err("INPUT_ARTIFACT_INVALID: duplicate stream link IDs".into());
    }
    if !layer
        .features
        .iter()
        .all(|f| matches!(f.geometry, Some(Geometry::LineString(_))))
    {
        return Err("INPUT_ARTIFACT_INVALID: streamnet links must be LineStrings".into());
    }
    let crs = prj_crs_json(&SpatialRef::from_layer(&layer))?;
    Ok(Streams {
        layer,
        crs,
        id_field,
        ds_field,
        order_field,
        id,
        ds,
        order,
    })
}

/// ISO WKB of a point or line string, with Z when any coordinate has one.
fn wkb_coords<C>(
    base: u32,
    coords: &[C],
    xyz: impl Fn(&C) -> (f64, f64, Option<f64>),
    single: bool,
) -> Vec<u8> {
    let z = coords.iter().any(|c| xyz(c).2.is_some());
    let mut out = vec![1u8];
    out.extend_from_slice(&(base + if z { 1000 } else { 0 }).to_le_bytes());
    if !single {
        out.extend_from_slice(&(coords.len() as u32).to_le_bytes());
    }
    for c in coords {
        let (x, y, cz) = xyz(c);
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        if z {
            out.extend_from_slice(&cz.unwrap_or(f64::NAN).to_le_bytes());
        }
    }
    out
}

/// One output column: name, values and pyarrow's pandas types.
struct Column {
    name: String,
    array: ArrayRef,
    pandas: (&'static str, &'static str),
}

fn int64(name: &str, values: Vec<i64>) -> Column {
    Column {
        name: name.into(),
        array: Arc::new(Int64Array::from(values)),
        pandas: ("int64", "int64"),
    }
}

fn strings(name: &str, values: Vec<String>) -> Column {
    Column {
        name: name.into(),
        array: Arc::new(StringArray::from(values)),
        pandas: ("unicode", "object"),
    }
}

fn geometry(values: Vec<Vec<u8>>) -> Column {
    let refs: Vec<&[u8]> = values.iter().map(Vec::as_slice).collect();
    Column {
        name: "geometry".into(),
        array: Arc::new(BinaryArray::from_vec(refs)),
        pandas: ("empty", "object"),
    }
}

/// Writes columns as GeoPandas' `to_parquet(index=False)` lays them out:
/// Snappy, dictionaries, chunk statistics, no covering, one row group per
/// 1 Mi rows, and the `pandas` metadata pyarrow records.
fn write_geoparquet(path: &str, columns: Vec<Column>, crs: &Value) -> Result<()> {
    let pandas = json!({
        "index_columns": [],
        "column_indexes": [],
        "columns": columns.iter().map(|c| json!({
            "name": c.name, "field_name": c.name, "pandas_type": c.pandas.0,
            "numpy_type": c.pandas.1, "metadata": null,
        })).collect::<Vec<_>>(),
        "attributes": {},
        // Retain the original creator ID so existing GeoParquet hashes stay valid.
        "creator": {"library": "taudem-rs", "version": env!("CARGO_PKG_VERSION")},
    });
    let fields: Vec<Field> = columns
        .iter()
        .map(|c| Field::new(&c.name, c.array.data_type().clone(), true))
        .collect();
    let schema = Arc::new(Schema::new_with_metadata(
        fields,
        HashMap::from([("pandas".to_string(), pandas.to_string())]),
    ));
    let batch = RecordBatch::try_new(
        schema.clone(),
        columns.into_iter().map(|c| c.array).collect(),
    )?;
    let options = GeoParquetWriteOptions {
        row_group_rows: 1 << 20,
        bbox_covering: BboxCovering::None,
        statistics: ColumnStatistics::Chunk,
        crs: Some(crs.clone()),
        ..GeoParquetWriteOptions::default()
    };
    write_arrow_layers_to_path(
        vec![ArrowLayer::new(None, schema, vec![Ok(batch)])],
        path,
        &options,
    )
    .map_err(|e| format!("writing {path}: {e}"))?;
    Ok(())
}

/// The GeoParquet `crs` of the DEM's CRS: PROJJSON as PROJ reads the
/// dataset's WKT, as GeoPandas records a rasterio CRS.
fn crs_json(crs: &SpatialRef) -> Result<Value> {
    crs_json_from(crs, false)
}

/// The GeoParquet `crs` of a shapefile's `.prj`: GDAL identifies it with an
/// EPSG CRS when it can, so GeoPandas records the database definition.
fn prj_crs_json(crs: &SpatialRef) -> Result<Value> {
    crs_json_from(crs, matches!(crs.authority(), Some(("EPSG", _))))
}

fn crs_json_from(crs: &SpatialRef, database: bool) -> Result<Value> {
    if database && let Ok(value) = crs.to_gdal_projjson(true) {
        return Ok(value);
    }
    if let Ok(value) = crs.to_gdal_projjson(false) {
        return Ok(value);
    }
    Ok(serde_json::from_str(
        &crs.to_projjson()
            .map_err(|e| format!("CRS as PROJJSON: {e}"))?,
    )?)
}

fn streams_columns(streams: &Streams) -> Result<Vec<Column>> {
    let fields = streams.layer.schema.fields();
    let features = &streams.layer.features;
    let mut columns = Vec::with_capacity(fields.len() + 1);
    for (i, field) in fields.iter().enumerate() {
        let renamed = if i == streams.id_field {
            Some(("terrain_stream_id", &streams.id))
        } else if i == streams.ds_field {
            Some(("downstream_terrain_stream_id", &streams.ds))
        } else if i == streams.order_field {
            Some(("original_strahler_order", &streams.order))
        } else {
            None
        };
        if let Some((name, values)) = renamed {
            columns.push(int64(name, values.clone()));
            continue;
        }
        fn value(f: &terrio::Feature, i: usize) -> &FieldValue {
            &f.attributes[i]
        }
        let column = match field.field_type {
            // pyogrio: DBF integers narrower than 10 digits are int32.
            FieldType::Integer if field.width < 10 => Column {
                name: field.name.clone(),
                array: Arc::new(Int32Array::from(
                    features
                        .iter()
                        .map(|f| value(f, i).as_i64().map(|v| v as i32))
                        .collect::<Vec<_>>(),
                )),
                pandas: ("int32", "int32"),
            },
            FieldType::Integer => Column {
                name: field.name.clone(),
                array: Arc::new(Int64Array::from(
                    features
                        .iter()
                        .map(|f| value(f, i).as_i64())
                        .collect::<Vec<_>>(),
                )),
                pandas: ("int64", "int64"),
            },
            FieldType::Float => Column {
                name: field.name.clone(),
                array: Arc::new(Float64Array::from(
                    features
                        .iter()
                        .map(|f| value(f, i).as_f64())
                        .collect::<Vec<_>>(),
                )),
                pandas: ("float64", "float64"),
            },
            FieldType::Boolean => Column {
                name: field.name.clone(),
                array: Arc::new(BooleanArray::from(
                    features
                        .iter()
                        .map(|f| value(f, i).as_bool())
                        .collect::<Vec<_>>(),
                )),
                pandas: ("bool", "bool"),
            },
            _ => Column {
                name: field.name.clone(),
                array: Arc::new(StringArray::from(
                    features
                        .iter()
                        .map(|f| match value(f, i) {
                            FieldValue::Null => None,
                            FieldValue::Text(s) => Some(s.clone()),
                            other => Some(other.to_string()),
                        })
                        .collect::<Vec<_>>(),
                )),
                pandas: ("unicode", "object"),
            },
        };
        columns.push(column);
    }
    columns.push(geometry(
        features
            .iter()
            .map(|f| match &f.geometry {
                Some(Geometry::LineString(coords)) => {
                    wkb_coords(2, coords, |c| (c.x, c.y, c.z), false)
                }
                _ => unreachable!("checked when read"),
            })
            .collect(),
    ));
    Ok(columns)
}

fn outlets_columns(streams: &Streams) -> Vec<Column> {
    let points = streams
        .layer
        .features
        .iter()
        .map(|f| match &f.geometry {
            Some(Geometry::LineString(coords)) => {
                wkb_coords(1, &coords[..1], |c| (c.x, c.y, c.z), true)
            }
            _ => unreachable!("checked when read"),
        })
        .collect();
    vec![
        int64("terrain_stream_id", streams.id.clone()),
        int64("downstream_terrain_stream_id", streams.ds.clone()),
        int64("original_strahler_order", streams.order.clone()),
        geometry(points),
        strings("basin_id", streams.id.iter().map(i64::to_string).collect()),
        strings(
            "terrain_catchment_id",
            streams.id.iter().map(|v| format!("link-{v}")).collect(),
        ),
    ]
}

fn subcatchment_columns(
    catchments: &[Catchment],
    streams: &Streams,
    grid: &GridInfo,
) -> Result<Vec<Column>> {
    let index: HashMap<i64, usize> = streams
        .id
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, i))
        .collect();
    let rows: Vec<usize> = catchments
        .iter()
        .map(|c| index.get(&i64::from(c.label)).copied())
        .collect::<Option<_>>()
        .ok_or("INPUT_ARTIFACT_INVALID: catchment has no original stream order")?;
    let shapes: Vec<(Vec<u8>, f64)> = catchments.par_iter().map(|c| c.wkb(&grid.gt)).collect();
    let ft2 = grid.ft_per_unit * grid.ft_per_unit;
    let ids: Vec<i64> = catchments.iter().map(|c| i64::from(c.label)).collect();
    let mut areas = Vec::with_capacity(shapes.len());
    let mut wkb = Vec::with_capacity(shapes.len());
    for (bytes, area) in shapes {
        wkb.push(bytes);
        areas.push(area * ft2 / SQFT_PER_SQMI);
    }
    Ok(vec![
        int64("terrain_stream_id", ids.clone()),
        geometry(wkb),
        int64(
            "downstream_terrain_stream_id",
            rows.iter().map(|&r| streams.ds[r]).collect(),
        ),
        int64(
            "original_strahler_order",
            rows.iter().map(|&r| streams.order[r]).collect(),
        ),
        strings(
            "terrain_catchment_id",
            ids.iter().map(|v| format!("link-{v}")).collect(),
        ),
        strings("basin_id", ids.iter().map(i64::to_string).collect()),
        Column {
            name: "area_sqmi".into(),
            array: Arc::new(Float64Array::from(areas)),
            pandas: ("float64", "float64"),
        },
        Column {
            name: "edge_contaminated".into(),
            array: Arc::new(BooleanArray::from(
                catchments
                    .iter()
                    .map(|c| c.stats.edge_contaminated)
                    .collect::<Vec<_>>(),
            )),
            pandas: ("bool", "bool"),
        },
    ])
}

/// JSON as Python's `json.dumps(value, indent=2, sort_keys=True) + "\n"`.
pub(crate) fn python_json(value: &Value) -> String {
    fn write(value: &Value, indent: usize, out: &mut String) {
        match value {
            Value::Object(map) if !map.is_empty() => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push_str("{\n");
                for (i, key) in keys.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    out.push_str(&Value::String((*key).clone()).to_string());
                    out.push_str(": ");
                    write(&map[*key], indent + 2, out);
                    out.push_str(if i + 1 < keys.len() { ",\n" } else { "\n" });
                }
                out.push_str(&" ".repeat(indent));
                out.push('}');
            }
            Value::Array(items) if !items.is_empty() => {
                out.push_str("[\n");
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&" ".repeat(indent + 2));
                    write(item, indent + 2, out);
                    out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
                }
                out.push_str(&" ".repeat(indent));
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write(value, 0, &mut out);
    out.push('\n');
    out
}

fn band_rows(options: &Options, grid: &GridInfo) -> Result<usize> {
    match options.get("--band-rows") {
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("invalid --band-rows {v:?}").into()),
        None => Ok(polygonize::default_band_rows(grid.width, grid.height)),
    }
}

/// Where [`write_products`] writes.
pub(crate) struct Products {
    pub(crate) subcatchments: String,
    pub(crate) streams: String,
    pub(crate) outlets: String,
    pub(crate) qa: String,
}

/// Writes the three GeoParquet files and `qa.json` as
/// `write_delineation_artifacts` writes them, from the traced catchments,
/// the stream table and the coverage QA accumulated while tracing. Returns
/// the QA summary.
pub(crate) fn write_products(
    catchments: &[Catchment],
    streams: &Streams,
    grid: &GridInfo,
    qa: &Qa,
    edge_check: bool,
    method: &str,
    paths: &Products,
) -> Result<Value> {
    let crs = crs_json(&grid.crs)?;
    let subcatchments = subcatchment_columns(catchments, streams, grid)?;
    write_geoparquet(&paths.streams, streams_columns(streams)?, &streams.crs)?;
    write_geoparquet(&paths.subcatchments, subcatchments, &crs)?;
    write_geoparquet(&paths.outlets, outlets_columns(streams), &crs)?;
    let mut summary = qa.summary((grid.width * grid.height) as u64, edge_check)?;
    let object = summary.as_object_mut().expect("an object");
    object.insert("catchment_count".into(), json!(catchments.len()));
    object.insert("flow_direction_method".into(), json!(method));
    object.insert("unique_receiver_method".into(), json!("d8"));
    object.insert("original_strahler_order_preserved".into(), json!(true));
    object.insert(
        "review_reason".into(),
        json!("Spatial review is assembled by the stage coordinator via ras2cng."),
    );
    std::fs::write(&paths.qa, python_json(&summary))?;
    Ok(summary)
}

/// `taudem-fast polygonize`.
pub fn run_polygonize(args: &[String]) -> Result<()> {
    let options = Options::parse(
        args,
        &[
            "-w",
            "-fel",
            "-checked",
            "-net",
            "-o",
            "--parent-domain",
            "--subject-area",
            "--flow-direction-method",
            "--subcatchments",
            "--streams",
            "--outlets",
            "--qa",
            "--band-rows",
        ],
        &["--no-edge-check"],
    )?;
    let start = Instant::now();
    let (labels_path, fel_path, checked_path, net_path) = (
        options.required("-w")?,
        options.required("-fel")?,
        options.required("-checked")?,
        options.required("-net")?,
    );
    let directory = options.required("-o")?;
    let method = options.get("--flow-direction-method").unwrap_or("d8");
    if !matches!(method, "d8" | "dinfinity") {
        return Err("flow_direction_method must be d8 or dinfinity".into());
    }
    let out = |flag: &str, name: &str| -> String {
        options.get(flag).map(str::to_string).unwrap_or_else(|| {
            Path::new(directory)
                .join(name)
                .to_string_lossy()
                .into_owned()
        })
    };
    std::fs::create_dir_all(directory)?;

    let mut fel = Raster::open(fel_path)?;
    let grid = area_grid_info(&fel)?;
    let mut labels = Raster::open(labels_path)?;
    let mut checked = Raster::open(checked_path)?;
    check_grid(&grid, &labels, "catchment_labels")?;
    check_grid(&grid, &checked, "checked contributing area")?;
    let streams = read_streams(net_path, &grid)?;
    let qa = qa_from_options(&options, &grid)?;
    let rows = band_rows(&options, &grid)?;
    let read_inputs = start.elapsed();

    let (fel_nodata, checked_nodata, label_nodata) =
        (Nodata::of(&fel), Nodata::of(&checked), Nodata::of(&labels));
    let traced = Instant::now();
    let catchments = {
        let source = Source {
            width: grid.width,
            fel: fel.tile_reader()?,
            fel_nodata,
            checked: checked.tile_reader()?,
            checked_nodata,
            labels: Some((labels.tile_reader()?, label_nodata)),
            qa: &qa,
        };
        polygonize::polygonize(grid.width, grid.height, &source, rows)?
    };
    let traced = traced.elapsed();
    if catchments.is_empty() {
        return Err("NO_QUALIFIED_CANDIDATES: stream threshold produced no catchments".into());
    }
    let writing = Instant::now();
    write_products(
        &catchments,
        &streams,
        &grid,
        &qa,
        !options.has("--no-edge-check"),
        method,
        &Products {
            subcatchments: out("--subcatchments", "subcatchments.geoparquet"),
            streams: out("--streams", "streams.geoparquet"),
            outlets: out("--outlets", "outlets.geoparquet"),
            qa: out("--qa", "qa.json"),
        },
    )?;
    eprintln!(
        "polygonize: {} catchments from {} x {} cells; inputs {:.3} s, trace {:.3} s, write {:.3} s, total {:.3} s",
        catchments.len(),
        grid.width,
        grid.height,
        read_inputs.as_secs_f64(),
        traced.as_secs_f64(),
        writing.elapsed().as_secs_f64(),
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

/// `taudem-fast edge-qa`.
pub fn run_edge_qa(args: &[String]) -> Result<()> {
    let options = Options::parse(
        args,
        &[
            "-fel",
            "-checked",
            "-qa",
            "--parent-domain",
            "--subject-area",
            "--band-rows",
        ],
        &["--no-edge-check"],
    )?;
    let mut fel = Raster::open(options.required("-fel")?)?;
    let grid = grid_info(&fel)?;
    let mut checked = Raster::open(options.required("-checked")?)?;
    check_grid(&grid, &checked, "checked contributing area")?;
    let qa = qa_from_options(&options, &grid)?;
    let rows = band_rows(&options, &grid)?;
    let (fel_nodata, checked_nodata) = (Nodata::of(&fel), Nodata::of(&checked));
    {
        let source = Source {
            width: grid.width,
            fel: fel.tile_reader()?,
            fel_nodata,
            checked: checked.tile_reader()?,
            checked_nodata,
            labels: None,
            qa: &qa,
        };
        (0..grid.height.div_ceil(rows))
            .into_par_iter()
            .try_for_each(|b| {
                let row = b * rows;
                let n = rows.min(grid.height - row);
                let mut labels = vec![BACKGROUND; n * grid.width];
                let mut edge = vec![false; n * grid.width];
                source.read(row, n, 0, &mut labels, &mut edge)
            })?;
    }
    let summary = qa.summary(
        (grid.width * grid.height) as u64,
        !options.has("--no-edge-check"),
    )?;
    std::fs::write(options.required("-qa")?, python_json(&summary))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_json_layout() {
        let value = json!({"b": {"y": 1, "x": true}, "a": "s", "c": {}});
        assert_eq!(
            python_json(&value),
            "{\n  \"a\": \"s\",\n  \"b\": {\n    \"x\": true,\n    \"y\": 1\n  },\n  \"c\": {}\n}\n"
        );
    }

    #[test]
    fn nodata_matches_gdal_float_tolerance() {
        let nd = Nodata {
            value: Some(-3.0e38),
            dtype: DataType::F32,
        };
        assert!(nd.masked(f64::from(-3.0e38f32)));
        assert!(!nd.masked(0.0));
        let none = Nodata {
            value: None,
            dtype: DataType::F32,
        };
        assert!(!none.masked(-3.0e38));
    }
}
