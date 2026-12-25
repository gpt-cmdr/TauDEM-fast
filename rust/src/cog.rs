// SPDX-License-Identifier: GPL-3.0-only
//! The Cloud Optimized GeoTIFFs of `fim-commander`'s `taudem-delineate`
//! stage, written by terrio's streaming COG writer.
//!
//! `fim-commander` (`methods/rog/delineate.py`, `write_delineation_artifacts`)
//! writes four Float32 COGs with rasterio's `COG` driver and its defaults
//! (LZW, 512 x 512 tiles, overviews down to one tile with GDAL's default COG
//! resampling, nodata -9999). This module writes the same four products with
//! the same pixel values and nodata masks ([`CogProduct`]):
//!
//! - `filled_dem.tif`: the filled DEM, -9999 where it is nodata;
//! - `flow_direction.tif`: D8 codes 1..8 as Float32, -9999 where none;
//! - `flow_accumulation_sqmi.tif`: the contributing area in square miles,
//!   `f32(f64(area) * (cell_area_sqft / 5280²))`, as NumPy computes
//!   `accumulation_sqmi` on a masked Float32 array ([`sqmi_per_cell`]);
//! - `edge_contamination.tif`: 1 where the DEM is valid and the checked
//!   area is nodata, 0 where both are valid, -9999 off the DEM.
//!
//! terrio's [`GeoTiffWriter`] writes a COG from rows given from the top
//! ([`CogFile`]). The fused tiled pipeline delivers tiles; [`CogTiles`]
//! keeps them in the pipeline's [`TileCache`] (under its budget) until a
//! whole row of tiles is in, then a background thread writes that row of
//! tiles in 512-row slabs. In memory, [`CogFile::write_with`] fills the slabs from whole
//! grids.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use terrio::crs::SpatialRef;
use terrio::formats::RasterDriver;
use terrio::raster::RasterData;
use terrio::{DataType, GeoTiffWriter, RasterDataset, RasterWriteOptions};

use crate::areal_scale::{NotAreaTrue, require_area_true};
use crate::tiling::{Error, Result, StoreOptions, Tier, TileCache, TileId, TileSpec, TileStore};
use crate::{DIRECTION_NODATA, FEL_NODATA, SCALAR_NODATA};

/// The nodata value of every product, as `fim-commander` writes it.
pub const COG_NODATA: f32 = -9999.0;

/// Square feet per square mile (`delineate.py`'s `SQFT_PER_SQMI`).
pub const SQFT_PER_SQMI: f64 = 5280.0 * 5280.0;

/// The COG tile side (GDAL's COG default `BLOCKSIZE`), and the rows of
/// each slab given to the writer.
pub const COG_BLOCK: usize = 512;

/// The four COG products, with their file names.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CogProduct {
    FilledDem,
    FlowDirection,
    FlowAccumulationSqmi,
    EdgeContamination,
}

impl CogProduct {
    pub const ALL: [Self; 4] = [
        Self::FilledDem,
        Self::FlowDirection,
        Self::FlowAccumulationSqmi,
        Self::EdgeContamination,
    ];

    /// The canonical file name `fim-commander` gives the product.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::FilledDem => "filled_dem.tif",
            Self::FlowDirection => "flow_direction.tif",
            Self::FlowAccumulationSqmi => "flow_accumulation_sqmi.tif",
            Self::EdgeContamination => "edge_contamination.tif",
        }
    }

    /// A short name for profiles and tile-store layers.
    pub fn name(self) -> &'static str {
        match self {
            Self::FilledDem => "filled_dem",
            Self::FlowDirection => "flow_direction",
            Self::FlowAccumulationSqmi => "flow_accumulation_sqmi",
            Self::EdgeContamination => "edge_contamination",
        }
    }
}

/// A filled elevation.
#[inline]
pub fn filled_value(fel: f32) -> f32 {
    if fel == FEL_NODATA { COG_NODATA } else { fel }
}

/// A D8 code (255 for none).
#[inline]
pub fn direction_value(code: u8) -> f32 {
    if code == DIRECTION_NODATA {
        COG_NODATA
    } else {
        f32::from(code)
    }
}

/// An area in cells (-1 for nodata) in square miles: a double product
/// rounded once to `f32`. `delineate.py` multiplies a *masked* Float32 array
/// by a Python float; `numpy.ma` turns the float into a 0-d float64 array,
/// so (unlike a plain array under NEP 50) the product is float64, which the
/// COG write casts to Float32.
#[inline]
pub fn accumulation_value(area: f32, sqmi_per_cell: f64) -> f32 {
    if area == SCALAR_NODATA {
        COG_NODATA
    } else {
        (f64::from(area) * sqmi_per_cell) as f32
    }
}

/// Edge contamination of a cell: `valid` (the DEM is valid there) and the
/// checked area.
#[inline]
pub fn edge_value(valid: bool, checked_area: f32) -> f32 {
    direction_value(edge_code(valid, checked_area))
}

/// Edge flags in the scratch cache, with the same nodata code as directions.
#[inline]
pub fn edge_code(valid: bool, checked_area: f32) -> u8 {
    if valid {
        u8::from(checked_area == SCALAR_NODATA)
    } else {
        DIRECTION_NODATA
    }
}

/// `delineate.py`'s D8 factor: `cell_area_sqft / SQFT_PER_SQMI` in double
/// precision ([`accumulation_value`] keeps it double).
pub fn sqmi_per_cell(cell_area_sqft: f64) -> f64 {
    cell_area_sqft / SQFT_PER_SQMI
}

/// The area of a cell on the map in square feet:
/// `|a * e| * (metres_per_unit / 0.3048)²` from the geotransform
/// (`[x0, a, b, y0, d, e]`) and the projected CRS's linear unit. It is the area
/// on the ground only where the CRS preserves area. That depends on the extent
/// of the grid, which this function does not get. Fails for a CRS that is not
/// projected or a grid that is rotated or not square.
#[deprecated(
    since = "0.1.3",
    note = "an area on the map; use `checked_cell_area_sqft` for areas on the ground"
)]
pub fn cell_area_sqft(geo_transform: [f64; 6], crs: &SpatialRef) -> Result<f64> {
    let [_, a, b, _, d, e] = geo_transform;
    let wkt = crs.to_wkt().or_else(|| crs.wkt.clone()).unwrap_or_default();
    let metres = linear_unit_metres(&wkt).ok_or_else(|| {
        Error::Invalid("CRS_OR_UNITS_UNVERIFIED: projected CRS with a linear unit required".into())
    })?;
    if b != 0.0 || d != 0.0 || ((a.abs() - e.abs()).abs() > 1e-8 * a.abs().max(e.abs())) {
        return Err(Error::Invalid(
            "CRS_OR_UNITS_UNVERIFIED: square north-up grid required".into(),
        ));
    }
    let ft_per_unit = metres / 0.3048;
    Ok((a * e).abs() * (ft_per_unit * ft_per_unit))
}

/// The cell area on the ground in square feet, as `delineate.py` computes it:
/// `|a * e| * (metres_per_unit / 0.3048)²` from the geotransform
/// (`[x0, a, b, y0, d, e]`) and the projected CRS's linear unit. Fails for a CRS
/// that is not projected or does not preserve area on the grid (`size` is its
/// width and height in cells; see [`require_area_true`]), and for a grid that is
/// rotated or not square.
pub fn checked_cell_area_sqft(
    geo_transform: [f64; 6],
    size: (usize, usize),
    crs: &SpatialRef,
) -> std::result::Result<f64, NotAreaTrue> {
    let [_, a, b, _, d, e] = geo_transform;
    let metres = require_area_true(geo_transform, size, crs)?;
    if b != 0.0 || d != 0.0 || ((a.abs() - e.abs()).abs() > 1e-8 * a.abs().max(e.abs())) {
        return Err(NotAreaTrue::Unverified(
            "square north-up grid required".into(),
        ));
    }
    let ft_per_unit = metres / 0.3048;
    Ok((a * e).abs() * (ft_per_unit * ft_per_unit))
}

/// The metres per linear unit of a projected CRS in WKT 1 (`PROJCS`'s
/// `UNIT`) or WKT 2 (`PROJCRS`'s `LENGTHUNIT`, directly or on its axes),
/// inside a compound CRS too; `None` for other CRSs.
pub fn linear_unit_metres(wkt: &str) -> Option<f64> {
    linear_unit_metres_as_written(wkt).map(exact_unit)
}

/// The US survey foot (1200/3937 m). WKT from GDAL writes it rounded to 15
/// digits (0.304800609601219), while rasterio's `linear_units_factor` gives
/// PROJ's constant, 0.30480060960121924 (one ulp above the double nearest
/// 1200/3937); fim-commander's cell areas and thresholds use the latter.
pub const US_SURVEY_FOOT_METRES: f64 = 0.304_800_609_601_219_24;

fn exact_unit(metres: f64) -> f64 {
    const US_SURVEY_FOOT: f64 = US_SURVEY_FOOT_METRES;
    if (metres - US_SURVEY_FOOT).abs() < 1e-14 {
        US_SURVEY_FOOT
    } else {
        metres
    }
}

fn linear_unit_metres_as_written(wkt: &str) -> Option<f64> {
    let root = wkt::parse(wkt)?;
    let projected = find_projected(&root)?;
    let unit_of = |node: &wkt::Node| {
        node.children()
            .find(|c| c.is("UNIT") || c.is("LENGTHUNIT"))
            .and_then(|u| u.number(1))
    };
    unit_of(projected).or_else(|| {
        projected
            .children()
            .filter(|c| c.is("AXIS"))
            .find_map(unit_of)
    })
}

/// Whether a geographic CRS in WKT 1 or WKT 2, inside a compound or bound CRS
/// too, gives its coordinates in degrees. Reads the units of the CRS and its
/// axes, not those of the prime meridian, which may differ.
pub(crate) fn angular_unit_is_degree(wkt: &str) -> bool {
    const GEOGRAPHIC: [&str; 5] = [
        "GEOGCS",
        "GEOGCRS",
        "GEOGRAPHICCRS",
        "GEODCRS",
        "GEODETICCRS",
    ];
    let Some(root) = wkt::parse(wkt) else {
        return false;
    };
    let Some(crs) = find_crs(&root, &GEOGRAPHIC) else {
        return false;
    };
    let mut units = std::iter::once(crs)
        .chain(crs.children().filter(|c| c.is("AXIS")))
        .flat_map(|node| node.children())
        .filter(|c| c.is("UNIT") || c.is("ANGLEUNIT"))
        .map(|unit| unit.number(1))
        .peekable();
    units.peek().is_some()
        && units.all(|u| u.is_some_and(|u| (u - 1.0f64.to_radians()).abs() < 1.0e-9))
}

/// The first node with one of `keywords`: the root, or a part of a compound
/// CRS or the source of a bound one.
fn find_crs<'a>(node: &'a wkt::Node, keywords: &[&str]) -> Option<&'a wkt::Node> {
    const AROUND: [&str; 4] = ["COMPD_CS", "COMPOUNDCRS", "BOUNDCRS", "SOURCECRS"];
    if keywords.iter().any(|k| node.is(k)) {
        return Some(node);
    }
    let around = AROUND.iter().any(|k| node.is(k));
    around
        .then(|| node.children().find_map(|c| find_crs(c, keywords)))
        .flatten()
}

fn find_projected(node: &wkt::Node) -> Option<&wkt::Node> {
    const PROJECTED: [&str; 3] = ["PROJCS", "PROJCRS", "PROJECTEDCRS"];
    find_crs(node, &PROJECTED)
}

mod wkt {
    //! A minimal WKT reader: keywords with bracketed arguments.

    pub enum Arg {
        Text(String),
        Node(Node),
    }

    pub struct Node {
        pub keyword: String,
        pub args: Vec<Arg>,
    }

    impl Node {
        pub fn is(&self, keyword: &str) -> bool {
            self.keyword.eq_ignore_ascii_case(keyword)
        }

        pub fn children(&self) -> impl Iterator<Item = &Node> {
            self.args.iter().filter_map(|a| match a {
                Arg::Node(n) => Some(n),
                Arg::Text(_) => None,
            })
        }

        /// The `index`th argument as a number.
        pub fn number(&self, index: usize) -> Option<f64> {
            match self.args.get(index)? {
                Arg::Text(t) => t.trim().parse().ok(),
                Arg::Node(_) => None,
            }
        }
    }

    pub fn parse(text: &str) -> Option<Node> {
        let chars: Vec<char> = text.chars().collect();
        let mut pos = 0;
        let node = node(&chars, &mut pos, 0)?;
        Some(node)
    }

    fn skip(chars: &[char], pos: &mut usize) {
        while *pos < chars.len() && chars[*pos].is_whitespace() {
            *pos += 1;
        }
    }

    fn node(chars: &[char], pos: &mut usize, depth: usize) -> Option<Node> {
        if depth > 64 {
            return None;
        }
        skip(chars, pos);
        let start = *pos;
        while *pos < chars.len() && (chars[*pos].is_alphanumeric() || chars[*pos] == '_') {
            *pos += 1;
        }
        let keyword: String = chars[start..*pos].iter().collect();
        skip(chars, pos);
        let close = match chars.get(*pos)? {
            '[' => ']',
            '(' => ')',
            _ => return None,
        };
        *pos += 1;
        let mut args = Vec::new();
        loop {
            skip(chars, pos);
            match *chars.get(*pos)? {
                c if c == close => {
                    *pos += 1;
                    return Some(Node { keyword, args });
                }
                ',' => *pos += 1,
                // The other kind of bracket: malformed, and no argument starts here.
                ']' | ')' => return None,
                '"' => {
                    *pos += 1;
                    let mut text = String::new();
                    loop {
                        let c = *chars.get(*pos)?;
                        *pos += 1;
                        if c == '"' {
                            // A doubled quote is a literal quote.
                            if chars.get(*pos) == Some(&'"') {
                                text.push('"');
                                *pos += 1;
                                continue;
                            }
                            break;
                        }
                        text.push(c);
                    }
                    args.push(Arg::Text(text));
                }
                _ => {
                    // A keyword with arguments, or a bare number or enum.
                    let mut end = *pos;
                    while end < chars.len() && !matches!(chars[end], ',' | '[' | '(' | ']' | ')') {
                        end += 1;
                    }
                    if matches!(chars.get(end), Some('[' | '(')) {
                        args.push(Arg::Node(node(chars, pos, depth + 1)?));
                    } else {
                        args.push(Arg::Text(chars[*pos..end].iter().collect()));
                        *pos = end;
                    }
                }
            }
        }
    }
}

/// The header of a product: the DEM's grid and CRS, one Float32 band with
/// nodata -9999 and `AREA_OR_POINT=Area` (as a raster rasterio creates),
/// without the DEM's other metadata.
pub fn cog_header(dem: &RasterDataset) -> RasterDataset {
    let mut header = dem.clone();
    header.raster.bands = 1;
    header.raster.data_type = DataType::F32;
    header.raster.data = RasterData::new_filled(DataType::F32, 0, 0.0);
    header.raster.nodata = f64::from(COG_NODATA);
    header.raster.metadata = vec![("AREA_OR_POINT".into(), "Area".into())];
    header.has_nodata = true;
    header.band_nodata.clear();
    header.metadata_domains.clear();
    header.band_metadata.clear();
    header.color_table.clear();
    header
}

/// The heap a streaming [`CogFile`] of `width` columns may hold at once:
/// the 512-row slab being filled, the shared slabs retained by Terrio's
/// in-flight tile compression and overview pyramid builds (`Arc<RasterData>`
/// without full-slab copies), and overview buffers, rounded up from
/// `--profile-json` runs (ELC).
pub fn streaming_bytes(width: usize) -> u64 {
    6 * (COG_BLOCK * width * 4) as u64
}

/// How many [`CogTiles`] writer threads may write at once: each writing
/// COG holds about [`streaming_bytes`].
#[derive(Debug)]
pub struct WriterSlots {
    free: Mutex<usize>,
    released: Condvar,
}

impl WriterSlots {
    pub fn new(slots: usize) -> Arc<Self> {
        Arc::new(Self {
            free: Mutex::new(slots.max(1)),
            released: Condvar::new(),
        })
    }

    /// Grants `extra` additional concurrent writer slots and wakes waiting writers.
    pub fn add_slots(&self, extra: usize) {
        if extra == 0 {
            return;
        }
        *lock(&self.free) += extra;
        self.released.notify_all();
    }

    fn acquire(&self, cancelled: &AtomicBool) -> Option<SlotGuard<'_>> {
        let mut free = lock(&self.free);
        while *free == 0 && !cancelled.load(Ordering::Acquire) {
            free = self.released.wait(free).unwrap_or_else(|p| p.into_inner());
        }
        if cancelled.load(Ordering::Acquire) {
            return None;
        }
        *free -= 1;
        Some(SlotGuard(self))
    }

    fn wake_cancelled(&self) {
        let _free = lock(&self.free);
        self.released.notify_all();
    }
}

struct SlotGuard<'a>(&'a WriterSlots);

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        *lock(&self.0.free) += 1;
        self.0.released.notify_one();
    }
}

/// One COG product written from rows given from the top.
pub struct CogFile {
    writer: GeoTiffWriter,
    path: PathBuf,
    width: usize,
    height: usize,
    rows: usize,
}

impl std::fmt::Debug for CogFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CogFile")
            .field("path", &self.path)
            .field("rows", &self.rows)
            .finish_non_exhaustive()
    }
}

impl CogFile {
    /// Creates `path` for a raster described by `header` ([`cog_header`]),
    /// with GDAL's COG defaults: LZW without a predictor, 512 x 512 tiles,
    /// overviews down to one tile, BigTIFF when needed.
    pub fn create(path: &Path, header: &RasterDataset) -> Result<Self> {
        let options = RasterWriteOptions {
            driver: Some(RasterDriver::Cog),
            ..Default::default()
        };
        let text = path
            .to_str()
            .ok_or_else(|| Error::Invalid(format!("{} is not valid UTF-8", path.display())))?;
        let writer = GeoTiffWriter::create(text, header, &options)?;
        Ok(Self {
            writer,
            path: path.to_owned(),
            width: header.raster.cols,
            height: header.raster.rows,
            rows: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Appends whole rows (a multiple of the width).
    pub fn write_rows(&mut self, rows: &[f32]) -> Result<()> {
        if !rows.len().is_multiple_of(self.width) {
            return Err(Error::Invalid(format!(
                "{} values are not whole rows of {}",
                rows.len(),
                self.width
            )));
        }
        let count = rows.len() / self.width;
        self.writer.write_rows_slice(rows, count, None)?;
        self.rows += count;
        Ok(())
    }

    /// Gives a completed slab to the writer for overview generation and compression.
    fn write_slab(&mut self, slab: Vec<f32>) -> Result<()> {
        debug_assert!(slab.len().is_multiple_of(self.width));
        let rows = slab.len() / self.width;
        self.writer
            .write_rows_owned(RasterData::F32(slab), rows, None)?;
        self.rows += rows;
        Ok(())
    }

    /// Writes every row: `fill(first_row, slab)` fills slabs of up to 512
    /// rows from the top.
    pub fn write_with(&mut self, mut fill: impl FnMut(usize, &mut [f32])) -> Result<()> {
        let mut slab = Vec::new();
        while self.rows < self.height {
            let count = (self.height - self.rows).min(COG_BLOCK);
            slab.resize(count * self.width, 0.0);
            fill(self.rows, &mut slab);
            self.write_rows(&slab)?;
        }
        Ok(())
    }

    /// Lays the file out; every row must have been written.
    pub fn finish(self) -> Result<()> {
        if self.rows != self.height {
            return Err(Error::Invalid(format!(
                "{}: {} of {} rows written",
                self.path.display(),
                self.rows,
                self.height
            )));
        }
        self.writer.finish()?;
        Ok(())
    }
}

/// A [`CogFile`] fed by tiles in any order. Tiles wait in a layer of the
/// pipeline's tile cache; each row of tiles is written, in 512-row slabs,
/// once all its tiles are in and the rows above it are written.
///
/// With `streaming`, a background thread writes each row of tiles as soon
/// as it can, so Terrio's tile compression and overview work overlap the
/// passes that follow. Otherwise
/// the tiles are compressed at once and everything is written by
/// [`Self::finish`] (a product whose tiles come late or out of order,
/// written once the other COGs are done).
pub struct CogTiles {
    shared: Arc<Shared>,
    writer: Option<std::thread::JoinHandle<Result<()>>>,
}

enum SlabCache {
    Floats(TileStore<f32>),
    Codes(TileStore<u8>),
}

struct Shared {
    spec: TileSpec,
    store: SlabCache,
    name: String,
    streaming: bool,
    slots: Option<Arc<WriterSlots>>,
    /// Tiles still missing in each row of tiles.
    remaining: Mutex<Vec<usize>>,
    /// Signalled when a row of tiles completes or the tiles are closed.
    ready: Condvar,
    /// No more tiles come ([`CogTiles::finish`], or dropped).
    closed: AtomicBool,
    /// A write failed: further tiles are refused.
    failed: AtomicBool,
    /// The next row of tiles to write.
    next: AtomicUsize,
    file: Mutex<Option<CogFile>>,
    buffers: Mutex<Vec<Vec<f32>>>,
}

impl std::fmt::Debug for CogTiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CogTiles")
            .field("spec", &self.shared.spec)
            .field("streaming", &self.shared.streaming)
            .finish_non_exhaustive()
    }
}

impl CogTiles {
    /// `file` must cover `spec`'s raster. `name` names the cache layer and
    /// the writer thread. A streaming writer thread writes only while it
    /// holds one of `slots`, when given.
    pub fn new(
        file: CogFile,
        spec: TileSpec,
        cache: &TileCache,
        name: &str,
        streaming: bool,
        slots: Option<Arc<WriterSlots>>,
    ) -> Result<Self> {
        Self::create(file, spec, cache, name, streaming, slots, false)
    }

    /// Stages byte codes and expands them to Float32 when a slab is ready.
    /// Supply the tile cores with [`Self::submit_codes`].
    pub fn new_codes(
        file: CogFile,
        spec: TileSpec,
        cache: &TileCache,
        name: &str,
        slots: Option<Arc<WriterSlots>>,
    ) -> Result<Self> {
        Self::create(file, spec, cache, name, true, slots, true)
    }

    fn create(
        file: CogFile,
        spec: TileSpec,
        cache: &TileCache,
        name: &str,
        streaming: bool,
        slots: Option<Arc<WriterSlots>>,
        codes: bool,
    ) -> Result<Self> {
        if (file.width, file.height) != (spec.raster_width(), spec.raster_height()) {
            return Err(Error::Invalid(format!(
                "{}: a {}x{} COG for a {}x{} tile grid",
                file.path.display(),
                file.width,
                file.height,
                spec.raster_width(),
                spec.raster_height()
            )));
        }
        let layer = format!("cog.{name}");
        let options = StoreOptions {
            initial: if streaming {
                Tier::Ram
            } else {
                Tier::Compressed
            },
            ..StoreOptions::default()
        };
        let store = if codes {
            SlabCache::Codes(cache.store(&layer, options))
        } else {
            SlabCache::Floats(cache.store(&layer, options))
        };
        let remaining = vec![spec.tiles_x() as usize; spec.tiles_y() as usize];
        let shared = Arc::new(Shared {
            spec,
            store,
            name: name.to_owned(),
            streaming,
            slots,
            remaining: Mutex::new(remaining),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            next: AtomicUsize::new(0),
            file: Mutex::new(Some(file)),
            buffers: Mutex::new(Vec::new()),
        });
        let writer = if streaming {
            let shared = Arc::clone(&shared);
            Some(
                std::thread::Builder::new()
                    .name(format!("taudem-cog-{name}"))
                    .spawn(move || shared.write_in_background())?,
            )
        } else {
            None
        };
        Ok(Self { shared, writer })
    }

    /// Gives tile `id`'s core, row-major, converting each value with `map`.
    pub fn submit_map<T: Copy>(
        &self,
        id: TileId,
        core: &[T],
        map: impl Fn(T) -> f32,
    ) -> Result<()> {
        self.submit_with(id, |values| {
            values.extend(core.iter().map(|&v| map(v)));
        })
    }

    /// Gives tile `id`'s core, row-major, as `fill` writes it into a reused
    /// buffer (given empty).
    pub fn submit_with(&self, id: TileId, fill: impl FnOnce(&mut Vec<f32>)) -> Result<()> {
        let mut buffer = lock(&self.shared.buffers).pop().unwrap_or_default();
        buffer.clear();
        fill(&mut buffer);
        if self.shared.spec.tile_size().1 <= COG_BLOCK {
            self.submit_core(id, Cow::Owned(buffer))
        } else {
            let result = self.submit(id, &buffer);
            lock(&self.shared.buffers).push(buffer);
            result
        }
    }

    /// Gives tile `id`'s core, row-major.
    pub fn submit(&self, id: TileId, core: &[f32]) -> Result<()> {
        self.submit_core(id, Cow::Borrowed(core))
    }

    fn submit_core(&self, id: TileId, core: Cow<'_, [f32]>) -> Result<()> {
        let shared = &*self.shared;
        let rect = shared.check_tile(id, core.len())?;
        let SlabCache::Floats(store) = &shared.store else {
            return Err(Error::Invalid("the COG expects byte codes".into()));
        };
        match core {
            Cow::Owned(data) => {
                debug_assert_eq!(shared.slabs_per_tile(), 1);
                store.put_owned(id, data)?;
            }
            Cow::Borrowed(data) => shared.stage_slabs(store, id, rect.width, data)?,
        }
        shared.complete_tile(id)
    }

    /// Gives one row-major tile of byte codes. Condenses nodata as 255.
    pub fn submit_codes(&self, id: TileId, core: &[u8]) -> Result<()> {
        let shared = &*self.shared;
        let rect = shared.check_tile(id, core.len())?;
        let SlabCache::Codes(store) = &shared.store else {
            return Err(Error::Invalid("the COG expects Float32 values".into()));
        };
        shared.stage_slabs(store, id, rect.width, core)?;
        shared.complete_tile(id)
    }

    /// Writes the remaining rows of tiles and lays the file out. Every tile
    /// must have been given.
    pub fn finish(mut self) -> Result<()> {
        let shared = Arc::clone(&self.shared);
        shared.close();
        if let Some(writer) = self.writer.take() {
            writer
                .join()
                .map_err(|_| Error::Invalid("the COG writer thread panicked".into()))??;
            // A complete background writer has already laid out the file.
            // An incomplete writer reports the missing rows without
            // competing for a slot held by another product.
            return shared.finish_file();
        }
        let _slot = shared.acquire_slot();
        shared.drain()?;
        shared.finish_file()
    }
}

impl Drop for CogTiles {
    /// An abandoned product (a run restarted or failed): its writer thread
    /// stops after the row of tiles it is writing.
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            self.shared.failed.store(true, Ordering::Release);
            if let Some(slots) = &self.shared.slots {
                slots.wake_cancelled();
            }
            self.shared.close();
            let _ = writer.join();
        }
    }
}

/// Lookup table matching [`direction_value`] for every byte code (255 -> [`COG_NODATA`]).
const DIRECTION_LUT: [f32; 256] = {
    let mut lut = [0.0f32; 256];
    let mut i = 0usize;
    while i < 256 {
        lut[i] = if i as u8 == DIRECTION_NODATA {
            COG_NODATA
        } else {
            i as f32
        };
        i += 1;
    }
    lut
};

impl Shared {
    fn check_tile(&self, id: TileId, len: usize) -> Result<crate::tiling::Rect> {
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::Invalid("an earlier COG write failed".into()));
        }
        let rect = self.spec.rect(id);
        if len != rect.width * rect.height {
            return Err(Error::Invalid(format!(
                "tile {id:?}: {len} values for a {}x{} core",
                rect.width, rect.height
            )));
        }
        Ok(rect)
    }

    fn slabs_per_tile(&self) -> usize {
        self.spec.tile_size().1.div_ceil(COG_BLOCK)
    }

    /// Store each slab separately so a tall tile is decoded once per slab.
    fn stage_slabs<T: crate::tiling::TileElement>(
        &self,
        store: &TileStore<T>,
        id: TileId,
        width: usize,
        core: &[T],
    ) -> Result<()> {
        let first = id.ty as usize * self.slabs_per_tile();
        for (n, slab) in core.chunks(width * COG_BLOCK).enumerate() {
            store.put(TileId::new(id.tx, (first + n) as u32), slab)?;
        }
        Ok(())
    }

    fn complete_tile(&self, id: TileId) -> Result<()> {
        let mut remaining = lock(&self.remaining);
        let row = &mut remaining[id.ty as usize];
        *row = row
            .checked_sub(1)
            .ok_or_else(|| Error::Invalid(format!("tile {id:?} given twice")))?;
        if *row == 0 {
            self.ready.notify_all();
        }
        Ok(())
    }

    fn close(&self) {
        let _remaining = lock(&self.remaining);
        self.closed.store(true, Ordering::Release);
        self.ready.notify_all();
    }

    /// Whether the next row of tiles is complete and unwritten.
    fn next_ready(&self, remaining: &[usize]) -> bool {
        let next = self.next.load(Ordering::Acquire);
        next < remaining.len() && remaining[next] == 0
    }

    /// The writer thread: waits for complete rows of tiles and writes them,
    /// until the tiles are closed and none is left.
    fn write_in_background(&self) -> Result<()> {
        // Keep one slot for the writer's entire active lifetime. While it
        // waits for input, Terrio still owns its overview and codec buffers.
        // Producers can continue staging into the spillable cache.
        let mut slot = None;
        loop {
            {
                let mut remaining = lock(&self.remaining);
                while !self.next_ready(&remaining) && !self.closed.load(Ordering::Acquire) {
                    remaining = self
                        .ready
                        .wait(remaining)
                        .unwrap_or_else(|p| p.into_inner());
                }
                if !self.next_ready(&remaining) {
                    return Ok(());
                }
            }
            if slot.is_none() {
                slot = self.acquire_slot();
            }
            if self.failed.load(Ordering::Acquire) {
                return Ok(());
            }
            let result = self.drain().and_then(|()| {
                if self.next.load(Ordering::Acquire) == self.spec.tiles_y() as usize {
                    // Release the buffers and lay out the file while the
                    // remaining pipeline stages and products keep working.
                    self.finish_file()
                } else {
                    Ok(())
                }
            });
            if let Err(error) = result {
                self.failed.store(true, Ordering::Release);
                return Err(error);
            }
            if self.next.load(Ordering::Acquire) == self.spec.tiles_y() as usize {
                return Ok(());
            }
        }
    }

    fn acquire_slot(&self) -> Option<SlotGuard<'_>> {
        let start = std::time::Instant::now();
        let slot = self
            .slots
            .as_deref()
            .and_then(|slots| slots.acquire(&self.failed));
        crate::profile::count_named(
            &format!("cog.{}.slot_wait_us", self.name),
            start.elapsed().as_micros() as u64,
        );
        slot
    }

    fn finish_file(&self) -> Result<()> {
        let Some(file) = lock(&self.file).take() else {
            return Ok(());
        };
        let written = self.next.load(Ordering::Acquire);
        if written != self.spec.tiles_y() as usize {
            return Err(Error::Invalid(format!(
                "{}: {written} of {} rows of tiles given",
                file.path.display(),
                self.spec.tiles_y()
            )));
        }
        let start = std::time::Instant::now();
        let result = file.finish();
        crate::profile::count_named(
            &format!("cog.{}.finalize_us", self.name),
            start.elapsed().as_micros() as u64,
        );
        result
    }

    /// Writes every complete row of tiles in order.
    fn drain(&self) -> Result<()> {
        while !self.failed.load(Ordering::Acquire) && self.next_ready(&lock(&self.remaining)) {
            self.write_next()?;
        }
        Ok(())
    }

    fn write_next(&self) -> Result<()> {
        let ty = self.next.load(Ordering::Acquire);
        let mut file = lock(&self.file);
        self.write_band(file.as_mut().expect("open until finished"), ty)?;
        self.next.store(ty + 1, Ordering::Release);
        Ok(())
    }

    fn write_band(&self, file: &mut CogFile, ty: usize) -> Result<()> {
        let spec = &self.spec;
        let width = spec.raster_width();
        let (_, th) = spec.tile_size();
        let height = th.min(spec.raster_height() - ty * th);
        let slabs = self.slabs_per_tile();
        let mut assemble = std::time::Duration::ZERO;
        let mut encode = std::time::Duration::ZERO;
        // Assemble on the dedicated writer thread without entering Rayon so slab
        // assembly overlaps Terrio's pool jobs instead of queueing behind them, and
        // reuse one tile decode buffer to avoid per-tile large-allocation page faults.
        let mut float_tile = if slabs == 1 {
            lock(&self.buffers).pop().unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut code_tile = Vec::new();
        for (n, first) in (0..height).step_by(COG_BLOCK).enumerate() {
            let start = std::time::Instant::now();
            let rows = (height - first).min(COG_BLOCK);
            let mut slab = vec![0.0f32; rows * width];
            let slab_ty = (ty * slabs + n) as u32;
            for tx in 0..spec.tiles_x() {
                let rect = spec.rect(TileId::new(tx, ty as u32));
                let id = TileId::new(tx, slab_ty);
                let rows = slab
                    .chunks_exact_mut(width)
                    .map(|r| &mut r[rect.x..rect.x + rect.width]);
                let missing = || Error::Invalid(format!("missing COG slab {id:?}"));
                match &self.store {
                    SlabCache::Floats(store) => {
                        if !store.take_into(id, &mut float_tile)? {
                            return Err(missing());
                        }
                        for (dst, src) in rows.zip(float_tile.chunks_exact(rect.width)) {
                            dst.copy_from_slice(src);
                        }
                        if slabs == 1 {
                            let mut buffers = lock(&self.buffers);
                            if buffers.len() < 8 {
                                buffers.push(std::mem::take(&mut float_tile));
                            }
                        }
                    }
                    SlabCache::Codes(store) => {
                        if !store.take_into(id, &mut code_tile)? {
                            return Err(missing());
                        }
                        for (dst, src) in rows.zip(code_tile.chunks_exact(rect.width)) {
                            for (v, &code) in dst.iter_mut().zip(src) {
                                *v = DIRECTION_LUT[usize::from(code)];
                            }
                        }
                    }
                }
            }
            assemble += start.elapsed();
            let start = std::time::Instant::now();
            file.write_slab(slab)?;
            encode += start.elapsed();
        }
        if slabs == 1 && float_tile.capacity() > 0 {
            let mut buffers = lock(&self.buffers);
            if buffers.len() < 8 {
                buffers.push(float_tile);
            }
        }
        for (kind, elapsed) in [("assemble_us", assemble), ("encode_us", encode)] {
            crate::profile::count_named(
                &format!("cog.{}.{kind}", self.name),
                elapsed.as_micros() as u64,
            );
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_follow_delineate_py() {
        assert_eq!(filled_value(FEL_NODATA), COG_NODATA);
        assert_eq!(filled_value(12.5), 12.5);
        assert_eq!(direction_value(DIRECTION_NODATA), COG_NODATA);
        assert_eq!(direction_value(7), 7.0);
        let f = sqmi_per_cell(96.87519375038748);
        assert_eq!(f, 96.87519375038748 / 27_878_400.0);
        assert_eq!(accumulation_value(SCALAR_NODATA, f), COG_NODATA);
        // Spring Creek: the double product rounds differently from an f32
        // product with the factor rounded to f32 first.
        let area = 13.0f32;
        assert_eq!(accumulation_value(area, f), (13.0 * f) as f32);
        assert_ne!(accumulation_value(area, f), area * f as f32);
        assert_eq!(edge_value(false, 1.0), COG_NODATA);
        assert_eq!(edge_value(true, SCALAR_NODATA), 1.0);
        assert_eq!(edge_value(true, 4.0), 0.0);
        for code in 0u8..=255 {
            assert_eq!(
                DIRECTION_LUT[usize::from(code)].to_bits(),
                direction_value(code).to_bits(),
                "code {code}"
            );
        }
    }

    #[test]
    fn mismatched_brackets_end_the_reader() {
        for text in [
            r#"GEOGCS["x")]"#,
            r#"PROJCS["x",)]"#,
            r#"PROJCS("x"]"#,
            r#"PROJCS["x",UNIT["metre",1)]"#,
            r#"GEOGCS["x""#,
            "PROJCS[",
            "]",
            "",
        ] {
            assert!(wkt::parse(text).is_none(), "{text}");
            assert_eq!(linear_unit_metres(text), None, "{text}");
            assert!(!angular_unit_is_degree(text), "{text}");
        }
        // Either kind of bracket may be used, each closed by its own kind.
        let mixed = r#"PROJCS("x",UNIT["metre",1])"#;
        assert_eq!(linear_unit_metres(mixed), Some(1.0));
    }

    #[test]
    fn projected_crs_spellings_and_bound_crs() {
        for keyword in ["PROJCS", "PROJCRS", "PROJECTEDCRS"] {
            let crs = format!(r#"{keyword}["x",LENGTHUNIT["foot",0.3048]]"#);
            for wkt in [
                crs.clone(),
                format!(r#"BOUNDCRS[SOURCECRS[{crs}],TARGETCRS[GEOGCRS["y"]]]"#),
                format!(r#"COMPOUNDCRS["z",{crs},VERTCRS["h"]]"#),
            ] {
                assert_eq!(linear_unit_metres(&wkt), Some(0.3048), "{wkt}");
            }
        }
        // The target of a bound CRS is not the CRS of the coordinates.
        let target =
            r#"BOUNDCRS[SOURCECRS[GEOGCRS["y"]],TARGETCRS[PROJCRS["x",LENGTHUNIT["m",1]]]]"#;
        assert_eq!(linear_unit_metres(target), None);
    }

    #[test]
    fn linear_units_from_wkt1_and_wkt2() {
        let wkt1 = r#"PROJCS["NAD83 / Texas Central (ftUS)",GEOGCS["NAD83",DATUM["North_American_Datum_1983",SPHEROID["GRS 1980",6378137,298.257222101]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]],PROJECTION["Lambert_Conformal_Conic_2SP"],UNIT["US survey foot",0.304800609601219],AXIS["Easting",EAST]]"#;
        assert_eq!(linear_unit_metres(wkt1), Some(US_SURVEY_FOOT_METRES));
        let wkt2 = r#"PROJCRS["NAD83(2011) / Louisiana South (ftUS)",BASEGEOGCRS["NAD83(2011)",DATUM["x",ELLIPSOID["GRS 1980",6378137,298.257222101,LENGTHUNIT["metre",1]]],PRIMEM["Greenwich",0,ANGLEUNIT["degree",0.0174532925199433]]],CONVERSION["x",METHOD["Lambert Conic Conformal (2SP)"]],CS[Cartesian,2],AXIS["easting (X)",east,ORDER[1],LENGTHUNIT["US survey foot",0.304800609601219]],AXIS["northing (Y)",north,ORDER[2],LENGTHUNIT["US survey foot",0.304800609601219]]]"#;
        assert_eq!(linear_unit_metres(wkt2), Some(US_SURVEY_FOOT_METRES));
        let metres = r#"PROJCRS["WGS 84 / UTM zone 15N",BASEGEOGCRS["WGS 84",DATUM["x",ELLIPSOID["WGS 84",6378137,298.257223563]]],CONVERSION["x",METHOD["Transverse Mercator"]],CS[Cartesian,2],AXIS["(E)",east],AXIS["(N)",north],LENGTHUNIT["metre",1]]"#;
        assert_eq!(linear_unit_metres(metres), Some(1.0));
        let compound = format!(r#"COMPD_CS["x",{wkt1},VERT_CS["NAVD88",UNIT["metre",1]]]"#);
        assert_eq!(linear_unit_metres(&compound), Some(US_SURVEY_FOOT_METRES));
        assert_eq!(
            linear_unit_metres(r#"GEOGCS["WGS 84",UNIT["degree",0.0174532925199433]]"#),
            None
        );
        assert_eq!(linear_unit_metres("not wkt"), None);
    }

    #[test]
    fn checked_cell_area_needs_a_grid_that_preserves_area() {
        let area = |epsg, transform| {
            let crs = SpatialRef::from_epsg(epsg).unwrap();
            checked_cell_area_sqft(transform, (72, 80), &crs)
        };
        let ten_metres = |west, north| [west, 10.0, 0.0, north, 0.0, -10.0];
        for (epsg, transform) in [
            (32616, ten_metres(500_000.0, 3_900_000.0)),
            // Web Mercator is within 1% on the equator.
            (3857, ten_metres(-9_684_795.699, 400.0)),
        ] {
            assert_eq!(area(epsg, transform), Ok(1_076.391_041_670_972), "{epsg}");
        }
        let distorted = area(3857, ten_metres(-9_684_795.699, 4_163_881.144));
        assert!(
            matches!(distorted, Err(NotAreaTrue::Distorted { low, .. }) if low > 1.49),
            "{distorted:?}"
        );
        for (epsg, transform) in [
            (4326, [-87.0, 0.001, 0.0, 35.0, 0.0, -0.001]),
            (32616, [500_000.0, 10.0, 0.0, 3_900_000.0, 0.0, -20.0]),
            (32616, [500_000.0, 8.0, 6.0, 3_900_000.0, 6.0, -8.0]),
        ] {
            let error = area(epsg, transform).unwrap_err();
            assert!(matches!(error, NotAreaTrue::Unverified(_)), "{error}");
        }
    }

    #[test]
    fn writer_slots_add_slots_wakes_waiter() {
        let slots = WriterSlots::new(1);
        let cancelled = AtomicBool::new(false);
        let first = slots.acquire(&cancelled).expect("first slot");
        let slots_bg = Arc::clone(&slots);
        let handle = std::thread::spawn(move || {
            let cancelled = AtomicBool::new(false);
            let _second = slots_bg.acquire(&cancelled).expect("second slot");
        });
        slots.add_slots(1);
        handle.join().unwrap();
        drop(first);
    }
}
