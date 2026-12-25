// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast delineate`: every product of fim-commander's `taudem-delineate`
//! stage from a DEM, in one process that reads the DEM once.
//!
//! The legacy stage (`methods/rog/delineate.py`) runs C++ TauDEM PitRemove,
//! D8FlowDir, AreaD8 twice (the primary area, checked unless
//! `edge_contamination_check` is off, and the checked area for edge flags),
//! Threshold and StreamNet under MPI, then reads the native files back in
//! Python (`read_taudem_outputs`) and writes four COGs, three GeoParquet
//! files and `qa.json` (`write_delineation_artifacts`). This command composes
//! the library stages that reproduce each step bit for bit, passing arrays
//! between them:
//!
//! 1. PitRemove, then the `filled_dem` COG (and the native raster);
//! 2. D8FlowDir, then the `flow_direction` COG;
//! 3. one dual AreaD8 accumulation for both areas, then the
//!    `flow_accumulation_sqmi` and `edge_contamination` COGs;
//! 4. Threshold of the primary area and StreamNet with `--emulate-ranks N`;
//! 5. the catchment polygons, stream and outlet tables and coverage QA of
//!    `taudem-fast polygonize`.
//!
//! In memory each whole-grid buffer is dropped after its last consumer. The
//! filled grid is needed by StreamNet only at stream cells, which are known
//! after AreaD8; it is kept compressed by row bands (about half its size)
//! so that flat routing can reuse the grid as scratch. `--mode tiled` runs
//! steps 1-3 in the fused tiled pipeline ([`crate::delineate_tiled`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use rayon::prelude::*;
use serde_json::{Value, json};
use taudem_fast::areal_scale::require_area_true;
use taudem_fast::cog::{self, CogFile, CogProduct};
use taudem_fast::polygonize::{self, BACKGROUND, LabelRows};
use taudem_fast::profile;
use taudem_fast::streamnet::{
    DecimalTies, StreamGeometry, StreamOptions, StreamSample, WATERSHED_NODATA, stream_cells,
    streamnet, write_shapefile_with_ties, write_tree_and_coords_with_ties,
};
use taudem_fast::threshold::{STREAM_NODATA, threshold};
use taudem_fast::tiling::{
    ExecutionMode, ExecutionOptions, TileElement, decode_tile, encode_tile, parse_bytes,
};
use taudem_fast::{
    ANGLE_NODATA, FEL_NODATA, Grid, SCALAR_NODATA, Surface, d8_steep, dinf_flow, pit_remove,
    try_area_d8_dual, try_area_dinf_dual,
};
use terrio::RasterDataset;

use crate::io::{Product, Raster, Result, write};
use crate::polygonize_cmd::{
    GridInfo, Products, Qa, area_grid_info, python_json, qa_masks, read_streams, write_products,
};

pub const HELP: &str = "\
taudem-fast delineate  -z DEM --out DIR (--stream-area-sqmi SQMI | --thresh CELLS)
                         [--emulate-ranks N] [--no-edge-check]
                         [--flow-direction-method d8|dinfinity]
                         [--parent-domain POLYGONS [--subject-area POLYGONS]]
                         [--write-native-rasters DIR] [--receipt-json PATH]
                         [--input-digest PATH=SHA256HEX]...
                         [--profile-json PATH] [--mode auto|in-memory|tiled]
                         [--max-memory BYTES] [--max-memory-hard BYTES]
                         [--tile-size CELLS] [--scratch-dir DIR]

delineate writes fim-commander's taudem-delineate products into DIR from the
DEM, read once: filled_dem.tif, flow_direction.tif, flow_accumulation_sqmi.tif
and edge_contamination.tif (Float32 COGs), subcatchments.geoparquet,
streams.geoparquet, outlets.geoparquet and qa.json. --stream-area-sqmi
converts square miles to a cell count as fim-commander does
(sqmi * 5280^2 / (|dx| * ft_per_unit)^2, formatted with 17 significant
digits and read as Float32 like TauDEM's Threshold); --thresh gives the
count directly. --emulate-ranks (default 8, fim-commander's mpi_ranks)
reproduces StreamNet's link numbering for that many MPI ranks.
--no-edge-check accumulates, thresholds and maps unchecked area;
edge flags and QA still use the checked area.
The DEM needs a projected CRS whose planar areas are within 2% of the area on
the ground, such as State Plane, UTM or an equal-area CRS; Web Mercator passes
only near the equator.
--flow-direction-method dinfinity maps D-infinity angles and area and uses
its checked area for edge flags. Streams and catchment labels use D8.
--write-native-rasters DIR also writes the files the C++ chain leaves:
filled_dem.tif, d8.tif, d8_slope.tif, d8_area_cells.tif,
d8_area_checked.tif, stream_mask.tif, original_strahler_order.tif,
catchment_labels.tif, streams.shp, stream_tree.dat and
stream_coordinates.dat, plus dinf.tif, dinf_slope.tif, dinf_area.tif and
dinf_area_checked.tif in D-infinity mode. When it is DIR itself, the filled_dem COG keeps the
name, as in fim-commander's output folder. --receipt-json records versions,
the source revision, input SHA-256 hashes, parameters, per-stage timings and
peak memory. Repeat --input-digest for inputs whose SHA-256 is already known.
The receipt marks supplied hashes as caller and hashes other inputs itself.
Tiled mode may raise --max-memory after Threshold, up to --max-memory-hard
(default twice --max-memory). The profile and receipt record any raise.";

/// fim-commander's default `mpi_ranks`.
const DEFAULT_RANKS: u32 = 8;

/// Rows per compressed band of the retained filled grid.
const FEL_BAND_ROWS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlowMethod {
    D8,
    Dinfinity,
}

pub(crate) const DINF_NATIVES: [&str; 4] = [
    "dinf.tif",
    "dinf_slope.tif",
    "dinf_area.tif",
    "dinf_area_checked.tif",
];

#[derive(Clone, Copy)]
pub(crate) struct DinfUnits {
    feet_per_unit: f64,
    contour_width_per_sqmi: f64,
}

impl DinfUnits {
    pub(crate) fn accumulation(self, area: f32) -> f32 {
        if area == SCALAR_NODATA {
            cog::COG_NODATA
        } else {
            // NumPy masked-array multiplication promotes both products to Float64.
            ((f64::from(area) * self.feet_per_unit) * self.contour_width_per_sqmi) as f32
        }
    }
}

pub(crate) fn angle_value(angle: f32) -> f32 {
    if angle == ANGLE_NODATA {
        cog::COG_NODATA
    } else {
        angle
    }
}

impl FlowMethod {
    pub fn name(self) -> &'static str {
        match self {
            Self::D8 => "d8",
            Self::Dinfinity => "dinfinity",
        }
    }
}

#[derive(Clone, Debug)]
pub enum ThresholdSpec {
    /// `--stream-area-sqmi`.
    SquareMiles(f64),
    /// `--thresh`, as given.
    Cells(String),
}

/// The Threshold cutoff and how it was derived.
#[derive(Clone, Debug)]
pub struct Cutoff {
    /// The text TauDEM's Threshold would parse.
    pub text: String,
    /// The cutoff in cells, as Threshold compares it.
    pub value: f32,
    pub stream_area_sqmi: Option<f64>,
    /// The cell area of the conversion: `(|dx| * ft_per_unit)^2`.
    pub threshold_cell_area_sqft: Option<f64>,
}

/// The parsed command line.
pub struct Request {
    pub dem: String,
    pub out: PathBuf,
    pub threshold: ThresholdSpec,
    pub ranks: u32,
    pub edge_check: bool,
    pub parent: Option<String>,
    pub subject: Option<String>,
    pub method: FlowMethod,
    pub natives: Option<PathBuf>,
    pub receipt: Option<String>,
    input_digests: HashMap<PathBuf, String>,
    pub profile: Option<String>,
    pub execution: ExecutionOptions,
    pub hard_memory_bytes: u64,
    pub argv: Vec<String>,
}

const VALUED: [&str; 17] = [
    "-z",
    "--out",
    "--stream-area-sqmi",
    "--thresh",
    "--emulate-ranks",
    "--parent-domain",
    "--subject-area",
    "--flow-direction-method",
    "--write-native-rasters",
    "--receipt-json",
    "--input-digest",
    "--profile-json",
    "--mode",
    "--max-memory",
    "--max-memory-hard",
    "--tile-size",
    "--scratch-dir",
];

impl Request {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut values: HashMap<&str, &str> = HashMap::new();
        let mut digests = Vec::new();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let flag = flag.as_str();
            let value = if flag == "--no-edge-check" {
                ""
            } else if VALUED.contains(&flag) {
                it.next()
                    .map(String::as_str)
                    .ok_or_else(|| format!("{flag} requires a value"))?
            } else {
                return Err(format!("unknown option {flag} for delineate\n{HELP}").into());
            };
            if flag == "--input-digest" {
                digests.push(value);
            } else if values.insert(flag, value).is_some() {
                return Err(format!("duplicate option {flag}").into());
            }
        }
        let required = |flag: &str| -> Result<String> {
            values
                .get(flag)
                .map(|v| v.to_string())
                .ok_or_else(|| format!("delineate requires {flag}\n{HELP}").into())
        };
        let threshold = match (values.get("--stream-area-sqmi"), values.get("--thresh")) {
            (Some(_), Some(_)) => {
                return Err("give --stream-area-sqmi or --thresh, not both".into());
            }
            (None, None) => {
                return Err(
                    format!("delineate requires --stream-area-sqmi or --thresh\n{HELP}").into(),
                );
            }
            (Some(v), None) => {
                let sqmi: f64 = v
                    .parse()
                    .ok()
                    .filter(|x: &f64| x.is_finite() && *x > 0.0)
                    .ok_or_else(|| format!("invalid --stream-area-sqmi value {v:?}"))?;
                ThresholdSpec::SquareMiles(sqmi)
            }
            (None, Some(v)) => {
                v.parse::<f32>()
                    .map_err(|_| format!("invalid --thresh value {v:?}"))?;
                ThresholdSpec::Cells(v.to_string())
            }
        };
        let ranks = values
            .get("--emulate-ranks")
            .map_or(Ok(DEFAULT_RANKS), |v| v.parse::<u32>())
            .map_err(|_| "--emulate-ranks must be a whole number")?;
        if ranks == 0 || ranks > i32::MAX as u32 {
            return Err("--emulate-ranks must be between 1 and 2147483647".into());
        }
        let method = match values.get("--flow-direction-method").copied() {
            None | Some("d8") => FlowMethod::D8,
            Some("dinfinity") => FlowMethod::Dinfinity,
            Some(other) => {
                return Err(format!(
                    "--flow-direction-method must be d8 or dinfinity, not {other}"
                )
                .into());
            }
        };
        if values.contains_key("--subject-area") && !values.contains_key("--parent-domain") {
            return Err("INPUT_ARTIFACT_INVALID: subject_area requires parent_domain".into());
        }
        let mut execution = ExecutionOptions::from_flags(|flag| values.get(flag).copied())?;
        let requested = execution.memory_budget();
        execution.max_memory = Some(requested);
        let hard_memory_bytes = if let Some(value) = values.get("--max-memory-hard") {
            let hard = parse_bytes(value).map_err(|e| format!("--max-memory-hard: {e}"))?;
            if hard < requested {
                return Err(format!(
                    "--max-memory-hard ({hard} bytes) must be at least --max-memory ({requested} bytes)"
                ).into());
            }
            hard
        } else {
            requested.saturating_mul(2)
        };
        let dem = required("-z")?;
        let parent = values.get("--parent-domain").map(|v| v.to_string());
        let subject = values.get("--subject-area").map(|v| v.to_string());
        if !digests.is_empty() && !values.contains_key("--receipt-json") {
            return Err("--input-digest requires --receipt-json".into());
        }
        let input_digests = parse_input_digests(
            &digests,
            [Some(dem.as_str()), parent.as_deref(), subject.as_deref()],
        )?;
        Ok(Self {
            dem,
            out: PathBuf::from(required("--out")?),
            threshold,
            ranks,
            edge_check: !values.contains_key("--no-edge-check"),
            parent,
            subject,
            method,
            natives: values.get("--write-native-rasters").map(PathBuf::from),
            receipt: values.get("--receipt-json").map(|v| v.to_string()),
            input_digests,
            profile: values.get("--profile-json").map(|v| v.to_string()),
            execution,
            hard_memory_bytes,
            argv: std::iter::once("delineate".to_string())
                .chain(args.iter().cloned())
                .collect(),
        })
    }

    /// The native file `name`, when native rasters are requested. The
    /// filled DEM's native file is skipped when the COG takes its name.
    pub fn native(&self, name: &str) -> Option<String> {
        let dir = self.natives.as_ref()?;
        if name == "filled_dem.tif" && self.natives_in_out() {
            return None;
        }
        Some(dir.join(name).to_string_lossy().into_owned())
    }

    fn natives_in_out(&self) -> bool {
        let Some(dir) = &self.natives else {
            return false;
        };
        match (std::fs::canonicalize(dir), std::fs::canonicalize(&self.out)) {
            (Ok(a), Ok(b)) => a == b,
            _ => dir == &self.out,
        }
    }

    pub fn product(&self, name: &str) -> PathBuf {
        self.out.join(name)
    }
}

/// Python's `format(x, ".17g")`.
pub fn python_g17(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.into();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let scientific = format!("{x:.16e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("an exponent");
    let exponent: i32 = exponent.parse().expect("a decimal exponent");
    let strip = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if (-4..17).contains(&exponent) {
        strip(&format!("{x:.*}", (16 - exponent) as usize))
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", strip(mantissa), exponent.abs())
    }
}

impl ThresholdSpec {
    /// The cutoff fim-commander passes to Threshold: `stream_area_sqmi *
    /// SQFT_PER_SQMI / cell_area_sqft`, with `cell_area_sqft = spacing**2`
    /// and `spacing = abs(transform.a) * ft_per_unit` (`execute_taudem`),
    /// formatted `.17g` and read as Float32. Square miles need a CRS that
    /// preserves area on the grid.
    pub fn resolve(&self, header: &RasterDataset) -> Result<Cutoff> {
        match self {
            Self::Cells(text) => Ok(Cutoff {
                text: text.clone(),
                value: text.parse()?,
                stream_area_sqmi: None,
                threshold_cell_area_sqft: None,
            }),
            &Self::SquareMiles(sqmi) => {
                let transform = header.geo_transform();
                let size = (header.raster.cols, header.raster.rows);
                let metres = require_area_true(transform, size, &header.crs())?;
                let spacing = transform[1].abs() * (metres / 0.3048);
                let cell_area = spacing * spacing;
                let cells = sqmi * cog::SQFT_PER_SQMI / cell_area;
                let text = python_g17(cells);
                Ok(Cutoff {
                    value: text.parse()?,
                    text,
                    stream_area_sqmi: Some(sqmi),
                    threshold_cell_area_sqft: Some(cell_area),
                })
            }
        }
    }
}

// --------------------------------------------------------------------------
// Stages, bit grids and the retained filled grid
// --------------------------------------------------------------------------

/// Per-stage wall time and memory for the receipt.
#[derive(Default)]
pub struct Stages {
    pub records: Vec<Value>,
}

#[must_use = "end the stage with Stages::end"]
pub struct Stage {
    name: String,
    span: profile::Span,
    start: Instant,
}

impl Stages {
    pub fn begin(&self, name: &str) -> Stage {
        Stage {
            name: name.to_string(),
            span: profile::span(format!("delineate.{name}")),
            start: Instant::now(),
        }
    }

    pub fn end(&mut self, stage: Stage) {
        let seconds = stage.start.elapsed().as_secs_f64();
        drop(stage.span);
        let span_name = format!("delineate.{}", stage.name);
        let report = profile::report();
        let heap_peak = report
            .spans
            .iter()
            .rev()
            .find(|s| s.name == span_name)
            .map_or(0, |s| s.heap_peak);
        let (process_peak, _) = profile::process_peaks();
        println!(
            "delineate {}: {seconds:.3} s (heap peak {:.0} MiB)",
            stage.name,
            heap_peak as f64 / (1u64 << 20) as f64
        );
        self.records.push(json!({
            "stage": stage.name,
            "seconds": seconds,
            "heap_peak_bytes": heap_peak,
            "process_peak_bytes_after": process_peak,
        }));
    }
}

/// One bit per cell.
pub fn bits(cells: usize, set: impl Fn(usize) -> bool + Sync) -> Vec<u64> {
    (0..cells.div_ceil(64))
        .into_par_iter()
        .map(|word| {
            let start = word * 64;
            (start..(start + 64).min(cells))
                .fold(0u64, |acc, i| acc | u64::from(set(i)) << (i - start))
        })
        .collect()
}

#[inline]
pub fn bit(bits: &[u64], i: usize) -> bool {
    bits[i / 64] >> (i % 64) & 1 == 1
}

/// The filled grid in compressed row bands, for StreamNet's elevations.
struct PackedRows {
    width: usize,
    bands: Vec<Vec<u8>>,
}

impl PackedRows {
    fn pack(values: &[f32], width: usize) -> Self {
        let bands = values
            .par_chunks(width * FEL_BAND_ROWS)
            .map(|band| {
                let mut out = Vec::new();
                encode_tile(band, <f32 as TileElement>::DEFAULT_PREFILTER, &mut out);
                out.shrink_to_fit();
                out
            })
            .collect();
        Self { width, bands }
    }

    fn bytes(&self) -> usize {
        self.bands.iter().map(Vec::len).sum()
    }

    /// Sets each sample's elevation (samples sorted by cell).
    fn sample(&self, samples: &mut [StreamSample]) -> Result<()> {
        let band_cells = self.width * FEL_BAND_ROWS;
        samples
            .par_chunk_by_mut(|a, b| a.cell as usize / band_cells == b.cell as usize / band_cells)
            .try_for_each(|chunk| {
                let band = chunk[0].cell as usize / band_cells;
                let mut values = Vec::new();
                decode_tile(&self.bands[band], &mut values).map_err(|e| e.to_string())?;
                for sample in chunk {
                    sample.elevation = values[sample.cell as usize - band * band_cells];
                }
                Ok::<(), String>(())
            })?;
        Ok(())
    }
}

// --------------------------------------------------------------------------
// The command
// --------------------------------------------------------------------------

/// What both modes hand to the network stage.
pub struct Drainage {
    pub grid: Grid,
    /// D8 codes 1..8, 0 unresolved, 255 nodata.
    pub direction: Vec<u8>,
    /// 1 on stream cells (Threshold's 1), else 0.
    pub source: Vec<u8>,
    /// One per stream cell in row-major order, with elevation and primary area.
    pub samples: Vec<StreamSample>,
    /// The DEM's valid cells.
    pub valid: Vec<u64>,
    /// Valid cells whose checked area is nodata.
    pub edge: Vec<u64>,
}

/// Everything shared by the two modes.
pub struct Context<'a> {
    pub request: &'a Request,
    pub cutoff: Cutoff,
    pub header: RasterDataset,
    pub spacing: Vec<(f64, f64)>,
    pub sqmi_per_cell: f64,
    pub dinf_units: Option<DinfUnits>,
    pub stages: Stages,
    pub counts: Vec<(&'static str, Value)>,
    pub memory_budget_raise: Option<Value>,
}

pub fn run(args: &[String]) -> Result<()> {
    let request = Request::parse(args)?;
    profile::start();
    let total = Instant::now();
    let hashing = request.receipt.as_ref().map(|_| {
        let inputs: Vec<(&'static str, String)> = [
            ("dem", Some(request.dem.clone())),
            ("parent_domain", request.parent.clone()),
            ("subject_area", request.subject.clone()),
        ]
        .into_iter()
        .filter_map(|(name, path)| path.map(|p| (name, p)))
        .collect();
        let digests = request.input_digests.clone();
        std::thread::spawn(move || hash_inputs(&inputs, &digests))
    });

    let stages = Stages::default();
    let open = stages.begin("open");
    let dem = Raster::open(&request.dem)?;
    let info = area_grid_info(&dem)?;
    let cutoff = request.threshold.resolve(&dem.header)?;
    let crs = dem.header.crs();
    let cell_area_sqft =
        cog::checked_cell_area_sqft(dem.header.geo_transform(), dem.dimensions(), &crs)?;
    let sqmi_per_cell = cog::sqmi_per_cell(cell_area_sqft);
    let dinf_units = if request.method == FlowMethod::Dinfinity {
        let wkt = crs.to_wkt().or_else(|| crs.wkt.clone()).unwrap_or_default();
        let metres =
            cog::linear_unit_metres(&wkt).ok_or("projected CRS with a linear unit required")?;
        Some(DinfUnits {
            feet_per_unit: metres / 0.3048,
            contour_width_per_sqmi: cell_area_sqft.sqrt() / cog::SQFT_PER_SQMI,
        })
    } else {
        None
    };
    let qa = qa_masks(request.parent.as_deref(), request.subject.as_deref(), &info)?;
    std::fs::create_dir_all(&request.out)
        .map_err(|e| format!("creating {}: {e}", request.out.display()))?;
    if let Some(dir) = &request.natives {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let (width, height) = dem.dimensions();
    let cells = width as u64 * height as u64;
    let tiled = wants_tiled(&request.execution, width, cells, request.method)?;
    println!(
        "Threshold: {} cells ({}), {} emulated ranks, edge check {}",
        cutoff.value,
        cutoff.text,
        request.ranks,
        if request.edge_check { "on" } else { "off" }
    );
    let mut context = Context {
        request: &request,
        cutoff,
        header: dem.header.clone(),
        spacing: dem.spacing()?,
        sqmi_per_cell,
        dinf_units,
        stages,
        counts: Vec::new(),
        memory_budget_raise: None,
    };
    context.stages.end(open);

    let summary = if tiled {
        crate::delineate_tiled::run(&mut context, dem, &info, qa)?
    } else {
        in_memory(&mut context, dem, |context, drainage| {
            network_and_vectors(context, &info, qa, drainage)
        })?
    };

    let total_s = total.elapsed().as_secs_f64();
    println!("delineate total: {total_s:.3} s");
    if let Some(path) = &request.profile {
        let json = profile::report().to_json(
            &[
                ("tool", profile::quote("taudem-fast")),
                ("version", profile::quote(env!("CARGO_PKG_VERSION"))),
                ("command", profile::quote("delineate")),
                ("threads", rayon::current_num_threads().to_string()),
                ("cells", cells.to_string()),
                ("total_s", format!("{total_s:.6}")),
                (
                    "memory_budget_raise",
                    json!(context.memory_budget_raise).to_string(),
                ),
            ],
            cells as usize,
        );
        std::fs::write(path, json).map_err(|e| format!("writing {path}: {e}"))?;
    }
    if let Some(path) = &request.receipt {
        let inputs = hashing
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| json!({"error": "hashing failed"}))
            })
            .unwrap_or(Value::Null);
        let receipt = receipt(&context, inputs, &summary, tiled, width, height, total_s);
        std::fs::write(path, python_json(&receipt)).map_err(|e| format!("writing {path}: {e}"))?;
    }
    Ok(())
}

/// The in-memory estimate's bytes per cell above the process baseline and
/// the COG writers' rows: ELC (1.14e9 cells) peaked at 11.8 bytes per cell
/// in all (`bench/results/wp-d5-delineate-2026-12.md`).
pub const IN_MEMORY_BYTES_PER_CELL: f64 = 12.0;
const IN_MEMORY_BASELINE: u64 = 64 << 20;

fn wants_tiled(
    execution: &ExecutionOptions,
    width: usize,
    cells: u64,
    method: FlowMethod,
) -> Result<bool> {
    // Two COG writers' row buffers overlap the grids at the peak.
    let bytes_per_cell = match method {
        FlowMethod::D8 => IN_MEMORY_BYTES_PER_CELL,
        FlowMethod::Dinfinity => 40.0,
    };
    let estimate = IN_MEMORY_BASELINE
        + (cells as f64 * bytes_per_cell) as u64
        + 2 * cog::streaming_bytes(width);
    let tiled = match execution.mode {
        ExecutionMode::Tiled => true,
        ExecutionMode::InMemory => {
            if cells > u64::from(u32::MAX) {
                return Err("in-memory delineate supports up to 4,294,967,295 cells".into());
            }
            false
        }
        ExecutionMode::Auto => {
            let tiled = cells > u64::from(u32::MAX) || estimate > execution.memory_budget();
            println!(
                "Mode: {} (in-memory estimate {:.0} MiB, budget {:.0} MiB)",
                if tiled { "tiled" } else { "in-memory" },
                estimate as f64 / (1u64 << 20) as f64,
                execution.memory_budget() as f64 / (1u64 << 20) as f64
            );
            tiled
        }
    };
    Ok(tiled)
}

/// An output write run in the background while later stages compute.
pub type Job<'a> = (
    String,
    Box<dyn FnOnce() -> std::result::Result<(), String> + Send + 'a>,
);

/// A native raster write, when requested.
fn native_job<'a>(
    request: &'a Request,
    header: &'a RasterDataset,
    name: &str,
    product: Product<'a>,
) -> Option<Job<'a>> {
    let path = request.native(name)?;
    Some((
        format!("write.native.{name}"),
        Box::new(move || write(&path, header, product).map_err(|e| format!("writing {path}: {e}"))),
    ))
}

/// One in-memory COG product from whole grids, in 512-row slabs.
fn cog_job<'a>(
    request: &'a Request,
    header: &'a RasterDataset,
    product: CogProduct,
    fill: impl Fn(std::ops::Range<usize>, &mut [f32]) + Send + 'a,
) -> Job<'a> {
    (
        format!("write.cog.{}", product.name()),
        Box::new(move || {
            let path = request.product(product.file_name());
            let header = cog::cog_header(header);
            let width = header.raster.cols;
            CogFile::create(&path, &header)
                .and_then(|mut file| {
                    file.write_with(|row, slab| fill(row * width..row * width + slab.len(), slab))?;
                    file.finish()
                })
                .map_err(|e| format!("writing {}: {e}", path.display()))
        }),
    )
}

/// Writes in progress on one background thread.
type Running<'scope> =
    std::thread::ScopedJoinHandle<'scope, Vec<(String, std::result::Result<(), String>, f64)>>;

/// Starts the jobs on one background thread, which runs them in order: on
/// ELC (1.14e9 cells) concurrent COG writers contended for the thread pool
/// and memory bandwidth and doubled the run time.
fn spawn<'scope, 'env>(
    scope: &'scope std::thread::Scope<'scope, 'env>,
    jobs: impl IntoIterator<Item = Option<Job<'env>>>,
) -> Running<'scope> {
    let jobs: Vec<Job<'env>> = jobs.into_iter().flatten().collect();
    scope.spawn(move || {
        jobs.into_iter()
            .map(|(name, job)| {
                let start = Instant::now();
                let result = job();
                (name, result, start.elapsed().as_secs_f64())
            })
            .collect()
    })
}

impl Context<'_> {
    pub(crate) fn stream_options(&self, height: usize) -> StreamOptions<'_> {
        let (dx, dy) = self.spacing[if self.spacing.len() == 1 {
            0
        } else {
            height / 2
        }];
        StreamOptions {
            ranks: self.request.ranks,
            single_watershed: false,
            geometry: StreamGeometry {
                transform: self.header.geo_transform(),
                geographic: self.header.crs().is_geographic(),
            },
            spacing: &self.spacing,
            cell_area: dx * dy,
        }
    }

    /// Waits for the jobs and records their times as background stages.
    fn join(&mut self, running: Running<'_>) -> Result<()> {
        let done = running
            .join()
            .map_err(|_| "a background write panicked".to_string())?;
        let mut failure = None;
        for (name, result, seconds) in done {
            println!("delineate {name}: {seconds:.3} s (background)");
            self.stages.records.push(json!({
                "stage": name,
                "seconds": seconds,
                "background": true,
            }));
            if let Err(e) = result {
                failure.get_or_insert(e);
            }
        }
        match failure {
            Some(e) => Err(e.into()),
            None => Ok(()),
        }
    }
}

/// The in-memory stages. Products are written on a background thread while
/// the next stage computes; `then` (StreamNet and the vectors) runs while
/// the area products are written.
fn in_memory(
    context: &mut Context<'_>,
    mut dem: Raster,
    then: impl FnOnce(&mut Context<'_>, Drainage) -> Result<Value>,
) -> Result<Value> {
    let request = context.request;
    let header = context.header.clone();
    let header = &header;
    let grid = dem.grid()?;
    let cells = grid.cells();
    let width = grid.width();
    let stage = context.stages.begin("read_dem");
    let nodata = dem.nodata();
    let mut z = dem.elevations()?;
    drop(dem);
    context.stages.end(stage);

    let stage = context.stages.begin("pitremove");
    pit_remove(grid, &mut z, nodata, false, None);
    context.stages.end(stage);

    let dinf_edge = if let Some(units) = context.dinf_units {
        Some(dinf_products(context, header, grid, &z, units)?)
    } else {
        None
    };
    let maps_d8 = dinf_edge.is_none();

    // The filled grid's products, while D8's steep pass runs; flat routing
    // then reuses the grid as scratch.
    let (valid, packed, steep) = std::thread::scope(|scope| -> Result<_> {
        let z = &z;
        let running = spawn(
            scope,
            [
                native_job(
                    request,
                    header,
                    "filled_dem.tif",
                    Product::Float(z, FEL_NODATA),
                ),
                Some(cog_job(
                    request,
                    header,
                    CogProduct::FilledDem,
                    |cells, slab| {
                        for (out, &v) in slab.iter_mut().zip(&z[cells]) {
                            *out = cog::filled_value(v);
                        }
                    },
                )),
            ],
        );
        let stage = context.stages.begin("retain_filled");
        let valid = bits(cells, |i| z[i] != FEL_NODATA);
        let packed = PackedRows::pack(z, width);
        profile::buffer("delineate.filled_packed", packed.bytes());
        context.stages.end(stage);
        let stage = context.stages.begin("d8flowdir.steep");
        let steep = d8_steep(grid, z, FEL_NODATA, &context.spacing);
        context.stages.end(stage);
        let slope = |row: usize, out: &mut [f32]| steep.slope_rows(z, row, out);
        if let Some((name, job)) = native_job(
            request,
            header,
            "d8_slope.tif",
            Product::FloatRows(&slope, SCALAR_NODATA),
        ) {
            let stage = context.stages.begin(&name);
            job()?;
            context.stages.end(stage);
        }
        context.join(running)?;
        Ok((valid, packed, steep))
    })?;
    context
        .counts
        .push(("filled_packed_bytes", json!(packed.bytes())));
    let stage = context.stages.begin("d8flowdir.flats");
    let direction = steep.resolve_flats(Surface::Owned(z));
    context.stages.end(stage);

    // The direction products, while AreaD8 accumulates once for both areas.
    let (area, checked_nodata) = std::thread::scope(|scope| -> Result<_> {
        let direction = &direction;
        let running = spawn(
            scope,
            [
                native_job(request, header, "d8.tif", Product::Direction(direction)),
                maps_d8.then(|| {
                    cog_job(request, header, CogProduct::FlowDirection, |cells, slab| {
                        for (out, &code) in slab.iter_mut().zip(&direction[cells]) {
                            *out = cog::direction_value(code);
                        }
                    })
                }),
            ],
        );
        let stage = context.stages.begin("aread8");
        let dual = try_area_d8_dual(grid, direction)?;
        let checked_nodata = bits(cells, |i| {
            dual.unchecked[i] == SCALAR_NODATA || dual.contaminated(i)
        });
        let area = if request.edge_check {
            dual.into_checked()
        } else {
            dual.unchecked
        };
        context.stages.end(stage);
        context.join(running)?;
        Ok((area, checked_nodata))
    })?;
    let edge =
        dinf_edge.unwrap_or_else(|| bits(cells, |i| bit(&valid, i) && bit(&checked_nodata, i)));

    // Threshold and StreamNet's samples; then the area products are written
    // while StreamNet and the polygonizer run.
    let stage = context.stages.begin("threshold");
    let cutoff = context.cutoff.value;
    let mut source = vec![0u8; cells];
    source
        .par_chunks_mut(width * 64)
        .zip(area.par_chunks(width * 64))
        .for_each(|(source, area)| {
            let mut codes = vec![0i16; area.len()];
            threshold(area, SCALAR_NODATA, cutoff, None, &mut codes);
            for (s, &c) in source.iter_mut().zip(&codes) {
                *s = u8::from(c == 1);
            }
        });
    let mut samples: Vec<StreamSample> = stream_cells(&direction, &source)
        .map(|cell| StreamSample {
            cell: cell as u32,
            elevation: 0.0,
            area: area[cell],
            outlet_id: None,
        })
        .collect();
    packed.sample(&mut samples)?;
    drop(packed);
    context.stages.end(stage);

    let factor = context.sqmi_per_cell;
    let drainage = Drainage {
        grid,
        direction,
        source,
        samples,
        valid: valid.clone(),
        edge,
    };
    let area = &area;
    let checked_nodata = &checked_nodata;
    let valid = &valid;
    let checked_rows = |row: usize, out: &mut [f32]| {
        let start = row * width;
        for (i, v) in out.iter_mut().enumerate() {
            *v = if bit(checked_nodata, start + i) {
                SCALAR_NODATA
            } else {
                area[start + i]
            };
        }
    };
    let stream_rows = |row: usize, out: &mut [i16]| {
        let start = row * width;
        threshold(
            &area[start..start + out.len()],
            SCALAR_NODATA,
            cutoff,
            None,
            out,
        );
    };
    let summary = std::thread::scope(|scope| -> Result<Value> {
        let running = spawn(
            scope,
            [
                maps_d8.then(|| {
                    cog_job(
                        request,
                        header,
                        CogProduct::FlowAccumulationSqmi,
                        move |cells, slab| {
                            for (out, &a) in slab.iter_mut().zip(&area[cells]) {
                                *out = cog::accumulation_value(a, factor);
                            }
                        },
                    )
                }),
                maps_d8.then(|| {
                    cog_job(
                        request,
                        header,
                        CogProduct::EdgeContamination,
                        move |cells, slab| {
                            for (out, cell) in slab.iter_mut().zip(cells) {
                                *out = cog::edge_value(
                                    bit(valid, cell),
                                    if bit(checked_nodata, cell) {
                                        SCALAR_NODATA
                                    } else {
                                        0.0
                                    },
                                );
                            }
                        },
                    )
                }),
                native_job(
                    request,
                    header,
                    "d8_area_cells.tif",
                    Product::Float(area, SCALAR_NODATA),
                ),
                if request.edge_check {
                    None
                } else {
                    native_job(
                        request,
                        header,
                        "d8_area_checked.tif",
                        Product::FloatRows(&checked_rows, SCALAR_NODATA),
                    )
                },
                native_job(
                    request,
                    header,
                    "stream_mask.tif",
                    Product::ShortRows(&stream_rows, STREAM_NODATA),
                ),
            ],
        );
        let summary = then(context, drainage);
        context.join(running)?;
        summary
    })?;
    if request.edge_check
        && let (Some(from), Some(to)) = (
            request.native("d8_area_cells.tif"),
            request.native("d8_area_checked.tif"),
        )
    {
        // The primary area is the checked area.
        std::fs::copy(&from, &to).map_err(|e| format!("writing {to}: {e}"))?;
    }
    Ok(summary)
}

fn dinf_products(
    context: &mut Context<'_>,
    header: &RasterDataset,
    grid: Grid,
    filled: &[f32],
    units: DinfUnits,
) -> Result<Vec<u64>> {
    let request = context.request;
    let stage = context.stages.begin("dinfflowdir");
    let flow = dinf_flow(
        grid,
        filled.to_vec(),
        FEL_NODATA,
        &context.spacing,
        request.natives.is_some(),
    );
    context.stages.end(stage);
    let stage = context.stages.begin("areadinf");
    let area = try_area_dinf_dual(grid, &flow.angle, ANGLE_NODATA, &context.spacing, None)?;
    let edge = bits(grid.cells(), |i| {
        filled[i] != FEL_NODATA && area.checked_missing(i)
    });
    context.stages.end(stage);

    let primary = |i| {
        if request.edge_check && area.checked_missing(i) {
            SCALAR_NODATA
        } else {
            area.unchecked[i]
        }
    };
    let rows = |row: usize, out: &mut [f32], checked: bool| {
        let start = row * grid.width();
        for (i, value) in (start..).zip(out) {
            *value = if checked && area.checked_missing(i) {
                SCALAR_NODATA
            } else {
                area.unchecked[i]
            };
        }
    };
    let primary_rows = |row, out: &mut [f32]| rows(row, out, request.edge_check);
    let checked_rows = |row, out: &mut [f32]| rows(row, out, true);
    std::thread::scope(|scope| {
        let running = spawn(
            scope,
            [
                native_job(
                    request,
                    header,
                    DINF_NATIVES[0],
                    Product::Float(&flow.angle, ANGLE_NODATA),
                ),
                flow.slope.as_ref().and_then(|slope| {
                    native_job(
                        request,
                        header,
                        DINF_NATIVES[1],
                        Product::Float(slope, SCALAR_NODATA),
                    )
                }),
                native_job(
                    request,
                    header,
                    DINF_NATIVES[2],
                    Product::FloatRows(&primary_rows, SCALAR_NODATA),
                ),
                native_job(
                    request,
                    header,
                    DINF_NATIVES[3],
                    Product::FloatRows(&checked_rows, SCALAR_NODATA),
                ),
                Some(cog_job(
                    request,
                    header,
                    CogProduct::FlowDirection,
                    |cells, slab| {
                        for (out, &angle) in slab.iter_mut().zip(&flow.angle[cells]) {
                            *out = angle_value(angle);
                        }
                    },
                )),
                Some(cog_job(
                    request,
                    header,
                    CogProduct::FlowAccumulationSqmi,
                    |cells, slab| {
                        for (out, i) in slab.iter_mut().zip(cells) {
                            *out = units.accumulation(primary(i));
                        }
                    },
                )),
                Some(cog_job(
                    request,
                    header,
                    CogProduct::EdgeContamination,
                    |cells, slab| {
                        for (out, i) in slab.iter_mut().zip(cells) {
                            *out = cog::edge_value(
                                filled[i] != FEL_NODATA,
                                if bit(&edge, i) { SCALAR_NODATA } else { 0.0 },
                            );
                        }
                    },
                )),
            ],
        );
        context.join(running)
    })?;
    Ok(edge)
}

/// Labels for the polygonizer from the in-memory watershed grid, with the
/// coverage QA of each band.
struct MemorySource<'a> {
    width: usize,
    labels: &'a [i32],
    valid: &'a [u64],
    edge: &'a [u64],
    qa: &'a Qa,
}

impl LabelRows for MemorySource<'_> {
    fn read(
        &self,
        row: usize,
        rows: usize,
        halo_rows: usize,
        labels: &mut [i32],
        edge: &mut [bool],
    ) -> std::result::Result<(), String> {
        let start = row * self.width;
        let mut valid = vec![false; rows * self.width];
        for (i, ((label, e), v)) in labels.iter_mut().zip(edge).zip(&mut valid).enumerate() {
            let cell = start + i;
            *v = bit(self.valid, cell);
            *e = bit(self.edge, cell);
            let l = self.labels[cell];
            // read_taudem_outputs: valid DEM, unmasked label and >= 0.
            *label = if *v && l != WATERSHED_NODATA && l >= 0 {
                l
            } else {
                BACKGROUND
            };
        }
        let own = halo_rows * self.width;
        let edge_own: Vec<bool> = (own..valid.len())
            .map(|i| bit(self.edge, start + i))
            .collect();
        self.qa
            .add(self.width, row + halo_rows, &valid[own..], &edge_own);
        Ok(())
    }
}

/// Removes a temporary directory when dropped.
struct TempDir(Option<PathBuf>);

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Some(dir) = &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// StreamNet, its native outputs, the catchment polygons, the GeoParquet
/// tables and `qa.json`. Returns the QA summary.
fn network_and_vectors(
    context: &mut Context<'_>,
    info: &GridInfo,
    qa: Qa,
    drainage: Drainage,
) -> Result<Value> {
    let Drainage {
        grid,
        direction,
        source,
        samples,
        valid,
        edge,
    } = drainage;
    let request = context.request;
    let stage = context.stages.begin("streamnet");
    let stream_cells = samples.len();
    let network = streamnet(
        grid,
        &direction,
        &source,
        &samples,
        context.stream_options(grid.height()),
    )?;
    drop((direction, source, samples));
    context.stages.end(stage);
    context.counts.push(("stream_cells", json!(stream_cells)));
    context.counts.push(("links", json!(network.links.len())));

    let width = grid.width();
    let order = network.order;
    let labels = network.labels;
    let links = network.links;
    let header = context.header.clone();
    let order_rows = |row: usize, out: &mut [i16]| {
        let start = row * width;
        out.copy_from_slice(&order[start..start + out.len()]);
    };
    // The order and label rasters are written while the streams are read
    // back and the catchments traced.
    let (catchments, streams) = std::thread::scope(|scope| -> Result<_> {
        let running = spawn(
            scope,
            [
                native_job(
                    request,
                    &header,
                    "original_strahler_order.tif",
                    Product::ShortRows(&order_rows, i16::MIN),
                ),
                native_job(
                    request,
                    &header,
                    "catchment_labels.tif",
                    Product::Int(&labels, WATERSHED_NODATA),
                ),
            ],
        );
        let traced = vectors(context, info, &qa, grid, &links, &labels, &valid, &edge);
        context.join(running)?;
        traced
    })?;
    drop((order, labels, links, valid, edge));
    write_vectors(context, info, &qa, catchments, &streams)
}

pub(crate) fn write_vectors(
    context: &mut Context<'_>,
    info: &GridInfo,
    qa: &Qa,
    catchments: Vec<polygonize::Catchment>,
    streams: &crate::polygonize_cmd::Streams,
) -> Result<Value> {
    let request = context.request;
    if catchments.is_empty() {
        return Err("NO_QUALIFIED_CANDIDATES: stream threshold produced no catchments".into());
    }
    context.counts.push(("catchments", json!(catchments.len())));

    let stage = context.stages.begin("write.vectors");
    let path = |name: &str| request.product(name).to_string_lossy().into_owned();
    let summary = write_products(
        &catchments,
        streams,
        info,
        qa,
        request.edge_check,
        request.method.name(),
        &Products {
            subcatchments: path("subcatchments.geoparquet"),
            streams: path("streams.geoparquet"),
            outlets: path("outlets.geoparquet"),
            qa: path("qa.json"),
        },
    )?;
    context.stages.end(stage);
    Ok(summary)
}

/// The stream table (through the shapefile fim-commander reads: DBF
/// widths, rounding and pyogrio's types, kept with the native files or in a
/// temporary folder) and the traced catchments.
#[allow(clippy::too_many_arguments)]
fn vectors(
    context: &mut Context<'_>,
    info: &GridInfo,
    qa: &Qa,
    grid: Grid,
    links: &[taudem_fast::streamnet::StreamLink],
    labels: &[i32],
    valid: &[u64],
    edge: &[u64],
) -> Result<(Vec<polygonize::Catchment>, crate::polygonize_cmd::Streams)> {
    let streams = write_streams(context, info, links)?;
    let stage = context.stages.begin("polygonize");
    let source = MemorySource {
        width: grid.width(),
        labels,
        valid,
        edge,
        qa,
    };
    let catchments = polygonize::polygonize(
        grid.width(),
        grid.height(),
        &source,
        polygonize::default_band_rows(grid.width(), grid.height()),
    )?;
    context.stages.end(stage);
    Ok((catchments, streams))
}

pub(crate) fn write_streams(
    context: &mut Context<'_>,
    info: &GridInfo,
    links: &[taudem_fast::streamnet::StreamLink],
) -> Result<crate::polygonize_cmd::Streams> {
    let request = context.request;
    let stage = context.stages.begin("write.streams");
    let (net, _temp) = match &request.natives {
        Some(dir) => (dir.join("streams.shp"), TempDir(None)),
        None => {
            let dir = request
                .execution
                .scratch_dir()
                .join(format!("taudem-fast-delineate-{}", std::process::id()));
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("creating {}: {e}", dir.display()))?;
            (dir.join("streams.shp"), TempDir(Some(dir)))
        }
    };
    let wkt = context.header.crs().to_wkt1_strict();
    let ties = match request.method {
        FlowMethod::D8 => DecimalTies::HostLegacy,
        FlowMethod::Dinfinity => DecimalTies::Even,
    };
    write_shapefile_with_ties(&net, links, wkt.as_deref(), ties)
        .map_err(|e| format!("writing {}: {e}", net.display()))?;
    if let (Some(tree), Some(coords)) = (
        request.native("stream_tree.dat"),
        request.native("stream_coordinates.dat"),
    ) {
        write_tree_and_coords_with_ties(
            std::io::BufWriter::new(std::fs::File::create(&tree)?),
            std::io::BufWriter::new(std::fs::File::create(&coords)?),
            links,
            ties,
        )?;
    }
    let streams = read_streams(&net.to_string_lossy(), info)?;
    context.stages.end(stage);

    Ok(streams)
}

// --------------------------------------------------------------------------
// The receipt
// --------------------------------------------------------------------------

fn parse_input_digests(
    digests: &[&str],
    inputs: [Option<&str>; 3],
) -> Result<HashMap<PathBuf, String>> {
    let mut supplied = HashMap::new();
    if digests.is_empty() {
        return Ok(supplied);
    }
    let inputs: Vec<_> = inputs
        .into_iter()
        .flatten()
        .filter_map(|path| std::fs::canonicalize(path).ok())
        .collect();
    for entry in digests {
        let (path, digest) = entry
            .rsplit_once('=')
            .filter(|(path, _)| !path.is_empty())
            .ok_or("--input-digest expects PATH=SHA256HEX")?;
        if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(
                format!("--input-digest for {path:?} requires 64 hexadecimal digits").into(),
            );
        }
        let resolved = std::fs::canonicalize(path)
            .map_err(|e| format!("--input-digest path {path:?} does not match an input: {e}"))?;
        if !inputs.contains(&resolved) || !resolved.is_file() {
            return Err(
                format!("--input-digest path {path:?} does not match an input file").into(),
            );
        }
        if supplied
            .insert(resolved, digest.to_ascii_lowercase())
            .is_some()
        {
            return Err(format!("duplicate --input-digest for input {path:?}").into());
        }
    }
    Ok(supplied)
}

fn hash_inputs(inputs: &[(&'static str, String)], digests: &HashMap<PathBuf, String>) -> Value {
    let mut out = serde_json::Map::new();
    for (name, path) in inputs {
        let supplied = (!digests.is_empty())
            .then(|| std::fs::canonicalize(path).ok())
            .flatten()
            .and_then(|p| digests.get(&p));
        let entry = if let Some(digest) = supplied {
            std::fs::metadata(path).map(|meta| (meta.len(), digest.clone(), "caller"))
        } else {
            crate::sha256::file(Path::new(path)).map(|(bytes, digest)| (bytes, digest, "computed"))
        };
        let value = match entry {
            Ok((bytes, sha256, source)) => {
                json!({"path": path, "bytes": bytes, "sha256": sha256, "digest_source": source})
            }
            Err(e) => json!({"path": path, "error": e.to_string()}),
        };
        out.insert((*name).to_string(), value);
    }
    Value::Object(out)
}

fn file_entry(path: &Path) -> Value {
    match std::fs::metadata(path) {
        Ok(meta) => json!({"path": path.to_string_lossy(), "bytes": meta.len()}),
        Err(_) => Value::Null,
    }
}

fn receipt(
    context: &Context<'_>,
    inputs: Value,
    summary: &Value,
    tiled: bool,
    width: usize,
    height: usize,
    total_s: f64,
) -> Value {
    let request = context.request;
    let mut outputs = serde_json::Map::new();
    for name in [
        "filled_dem.tif",
        "flow_direction.tif",
        "flow_accumulation_sqmi.tif",
        "edge_contamination.tif",
        "subcatchments.geoparquet",
        "streams.geoparquet",
        "outlets.geoparquet",
        "qa.json",
    ] {
        outputs.insert(name.into(), file_entry(&request.product(name)));
    }
    let mut natives = serde_json::Map::new();
    if let Some(dir) = &request.natives {
        for name in [
            "filled_dem.tif",
            "d8.tif",
            "d8_slope.tif",
            "d8_area_cells.tif",
            "d8_area_checked.tif",
            "stream_mask.tif",
            "original_strahler_order.tif",
            "catchment_labels.tif",
            "streams.shp",
            "stream_tree.dat",
            "stream_coordinates.dat",
        ] {
            natives.insert(name.into(), file_entry(&dir.join(name)));
        }
        if request.method == FlowMethod::Dinfinity {
            for name in DINF_NATIVES {
                natives.insert(name.into(), file_entry(&dir.join(name)));
            }
        }
    }
    let (process_peak, process_commit) = profile::process_peaks();
    let cutoff = &context.cutoff;
    json!({
        "tool": "taudem-fast",
        "command": "delineate",
        "version": env!("CARGO_PKG_VERSION"),
        "git_sha": env!("TAUDEM_FAST_GIT_SHA"),
        "terrio_source": env!("TAUDEM_FAST_TERRIO_SOURCE"),
        "argv": request.argv,
        "threads": rayon::current_num_threads(),
        "mode": if tiled { "tiled" } else { "in-memory" },
        "inputs": inputs,
        "parameters": {
            "stream_area_sqmi": cutoff.stream_area_sqmi,
            "threshold_cell_area_sqft": cutoff.threshold_cell_area_sqft,
            "threshold_cells_text": cutoff.text,
            "threshold_cells_f32": f64::from(cutoff.value),
            "emulate_ranks": request.ranks,
            "edge_contamination_check": request.edge_check,
            "flow_direction_method": request.method.name(),
            "parent_domain": request.parent,
            "subject_area": request.subject,
            "execution_mode": request.execution.mode.name(),
            "max_memory_bytes": request.execution.memory_budget(),
            "max_memory_hard_bytes": request.hard_memory_bytes,
            "tile_size": request.execution.tile_size,
            "write_native_rasters": request.natives.as_ref().map(|d| d.to_string_lossy()),
        },
        "grid": {
            "width": width,
            "height": height,
            "cells": width as u64 * height as u64,
            "sqmi_per_cell": context.sqmi_per_cell,
        },
        "counts": context.counts.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect::<serde_json::Map<_, _>>(),
        "qa_status": summary.get("qa_status"),
        "outputs": outputs,
        "native_outputs": natives,
        "memory_budget_raise": context.memory_budget_raise,
        "stages": context.stages.records,
        "memory": {
            "heap_peak_bytes": profile::heap_peak(),
            "process_peak_bytes": process_peak,
            "process_peak_commit_bytes": process_commit,
        },
        "total_seconds": total_s,
    })
}

#[cfg(test)]
mod tests {
    use super::{Request, ThresholdSpec, hash_inputs, parse_input_digests, python_g17};
    use std::path::Path;
    use terrio::raster::CrsInfo;
    use terrio::{Raster, RasterConfig, RasterDataset};

    #[test]
    fn input_receipt_uses_caller_digest_and_hashes_unsupplied_files() {
        let supplied = "AB".repeat(32);
        let entry = format!("./Cargo.toml={supplied}");
        let inputs = [Some("Cargo.toml"), Some("Cargo.lock"), None];
        let parsed = parse_input_digests(&[&entry], inputs).unwrap();
        let receipt = hash_inputs(
            &[
                ("dem", "Cargo.toml".into()),
                ("parent_domain", "Cargo.lock".into()),
            ],
            &parsed,
        );
        let (size, digest) = crate::sha256::file(Path::new("Cargo.lock")).unwrap();
        assert_eq!(receipt["dem"]["sha256"], supplied.to_ascii_lowercase());
        assert_eq!(receipt["dem"]["digest_source"], "caller");
        assert_eq!(receipt["parent_domain"]["sha256"], digest);
        assert_eq!(receipt["parent_domain"]["bytes"], size);
        assert_eq!(receipt["parent_domain"]["digest_source"], "computed");
    }

    #[test]
    fn input_digest_cli_matches_inputs_and_rejects_invalid_digests() {
        let digest = "0".repeat(64);
        let dem = format!("Cargo.toml={digest}");
        let parent = format!("Cargo.lock={digest}");
        let parse = |options: &[&str]| {
            Request::parse(
                &[
                    "-z",
                    "Cargo.toml",
                    "--parent-domain",
                    "Cargo.lock",
                    "--out",
                    "out",
                    "--thresh",
                    "1",
                    "--receipt-json",
                    "receipt.json",
                ]
                .into_iter()
                .chain(options.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>(),
            )
        };
        let request = parse(&["--input-digest", &dem, "--input-digest", &parent]).unwrap();
        assert_eq!(request.input_digests.len(), 2);
        for (entry, expected) in [
            ("Cargo.toml=xyz".to_string(), "64 hexadecimal digits"),
            (
                format!("Cargo.toml={}", "g".repeat(64)),
                "64 hexadecimal digits",
            ),
            (format!("src/main.rs={digest}"), "does not match an input"),
            (format!("missing-file={digest}"), "does not match an input"),
            ("Cargo.toml".to_string(), "PATH=SHA256HEX"),
        ] {
            let err = parse(&["--input-digest", &entry]).err().unwrap();
            assert!(err.to_string().contains(expected), "{err}");
        }
        let err = parse(&["--input-digest", &dem, "--input-digest", &dem])
            .err()
            .unwrap();
        assert!(err.to_string().contains("duplicate --input-digest"));
    }

    #[test]
    fn hard_memory_defaults_to_twice_the_requested_cap() {
        let parse = |options: &[&str]| {
            Request::parse(
                &[
                    "-z",
                    "dem.tif",
                    "--out",
                    "out",
                    "--thresh",
                    "1",
                    "--max-memory",
                    "3G",
                ]
                .into_iter()
                .chain(options.iter().copied())
                .map(str::to_string)
                .collect::<Vec<_>>(),
            )
        };
        assert_eq!(parse(&[]).unwrap().hard_memory_bytes, 6 << 30);
        assert_eq!(
            parse(&["--max-memory-hard", "4G"])
                .unwrap()
                .hard_memory_bytes,
            4 << 30
        );
        let err = parse(&["--max-memory-hard", "2G"]).err().unwrap();
        assert!(err.to_string().contains("must be at least --max-memory"));
    }

    #[test]
    fn g17_matches_python() {
        assert_eq!(python_g17(1.0), "1");
        assert_eq!(python_g17(0.1), "0.10000000000000001");
        assert_eq!(python_g17(27878400.0), "27878400");
        assert_eq!(python_g17(2787.84), "2787.8400000000001");
        assert_eq!(python_g17(1e17), "1e+17");
        assert_eq!(python_g17(1.5e-5), "1.5e-05");
        assert_eq!(python_g17(123456.789), "123456.789");
        assert_eq!(python_g17(0.0001), "0.0001");
    }

    /// The resolver checks the grid itself. `delineate` also does so before it,
    /// which would hide a resolver that does not. A count of cells needs no check.
    #[test]
    fn square_miles_resolve_only_on_a_grid_that_preserves_area() {
        let header = |epsg, x_min, y_min| {
            let raster = Raster::new(RasterConfig {
                cols: 72,
                rows: 80,
                bands: 1,
                x_min,
                y_min,
                cell_size: 10.0,
                crs: CrsInfo::from_epsg(epsg),
                ..Default::default()
            });
            RasterDataset::new(raster, true)
        };
        let square_miles = ThresholdSpec::SquareMiles(0.001);
        let utm = header(32616, 500_000.0, 3_900_000.0);
        let cutoff = square_miles.resolve(&utm).unwrap();
        // Python: format(0.001 * 5280.0**2 / (10.0 * (1.0 / 0.3048))**2, ".17g")
        assert_eq!(cutoff.text, "25.899881103360009");
        assert_eq!(cutoff.value, 25.899_881);
        assert_eq!(cutoff.stream_area_sqmi, Some(0.001));

        for (distorted, scale) in [
            // Web Mercator at 35 N and polar stereographic at 80 N.
            (header(3857, -9_684_795.0, 4_163_081.0), "1.493"),
            (header(3413, 0.0, -1_086_800.0), "0.955"),
        ] {
            let error = square_miles.resolve(&distorted).unwrap_err().to_string();
            assert!(error.starts_with("CRS_OR_UNITS_UNVERIFIED"), "{error}");
            let ratio = format!("planar area is {scale}");
            assert!(error.contains(&ratio), "{error}");
            let count = ThresholdSpec::Cells("17".into());
            let cells = count.resolve(&distorted).unwrap();
            assert_eq!((cells.text.as_str(), cells.value), ("17", 17.0));
            assert_eq!(cells.stream_area_sqmi, None);
            assert_eq!(cells.threshold_cell_area_sqft, None);
        }
    }

    #[test]
    fn us_survey_foot_threshold_matches_fim_commander() {
        // Python on ELC (3 ftUS cells), with rasterio's linear_units_factor:
        // format(1.0 * 5280.0**2 / (3.0 * (0.30480060960121924 / 0.3048))**2, ".17g")
        let wkt = r#"PROJCS["x",GEOGCS["NAD83",DATUM["d",SPHEROID["GRS 1980",6378137,298.257222101]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]],PROJECTION["Transverse_Mercator"],UNIT["US survey foot",0.304800609601219]]"#;
        let metres = taudem_fast::cog::linear_unit_metres(wkt).unwrap();
        let spacing = 3.0f64.abs() * (metres / 0.3048);
        let cells = 1.0 * taudem_fast::cog::SQFT_PER_SQMI / (spacing * spacing);
        assert_eq!(python_g17(cells), "3097587.609612389");
    }
}
