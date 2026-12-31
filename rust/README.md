# TauDEM-fast command reference

TauDEM-fast is a Rust port of [TauDEM](https://github.com/dtarb/TauDEM) by
David Tarboton, Utah State University, distributed under `GPL-3.0-only` (see
`LICENSE` and the upstream notice in `license.txt`).

Install from crates.io with `cargo install taudem-fast` (or add the `taudem_fast`
library with `cargo add taudem-fast`), or build from source with
`cargo build --release --locked` from this directory. The executable is
`target/release/taudem-fast` (`.exe` on Windows). Set `RAYON_NUM_THREADS` to
limit the number of compute and GeoTIFF worker threads. After 0.1.2 the Windows
program in a GitHub release and in the PyPI wheel is signed by CLB Engineering
Corporation; one you build yourself is not.

```text
taudem-fast pitremove -z dem.tif -fel fel.tif [-4] [-depmask mask.tif]
taudem-fast d8flowdir -fel fel.tif -p p.tif -sd8 sd8.tif
taudem-fast aread8 -p p.tif -ad8 ad8.tif [-nc | --ad8-nc ad8nc.tif] [--exact-area]
taudem-fast threshold -ssa area.tif -src src.tif [-thresh 100] [-mask mask.tif]
taudem-fast dinfflowdir -fel fel.tif -ang ang.tif -slp slp.tif
taudem-fast areadinf -ang ang.tif -sca sca.tif [-wg weights.tif] [-nc | --sca-nc unchecked.tif] [--geodesic-area]
taudem-fast dinfdistdown -ang ang.tif -src src.tif -dd dd.tif [-fel fel.tif] [-m ave|max|min h|v|p|s] [-wg weights.tif] [-nc]
taudem-fast streamnet -fel fel.tif -p p.tif -ad8 ad8.tif -src src.tif \
                     -ord ord.tif -tree tree.dat -coord coord.dat -net net.shp -w w.tif \
                     [--emulate-ranks N] [-sw] [--geodesic-area]
taudem-fast pipeline -z dem.tif [-fel fel.tif] [-p p.tif] [-sd8 sd8.tif] [-ad8 ad8.tif]
                   [-4] [-depmask mask.tif] [-nc | --ad8-nc ad8nc.tif]
                   [-src src.tif [-thresh 100]]
taudem-fast pipeline --dinf -z dem.tif [-fel fel.tif] [-ang ang.tif] [-slp slp.tif]
                   [-sca sca.tif] [-4] [-depmask mask.tif] [-nc | --sca-nc unchecked.tif] [--geodesic-area]
taudem-fast polygonize -w w.tif -fel fel.tif -checked ad8.tif -net net.shp -o DIR [...]
taudem-fast edge-qa -fel fel.tif -checked ad8.tif -qa qa.json [...]
taudem-fast delineate -z dem.tif --out DIR (--stream-area-sqmi SQMI | --thresh CELLS) [...]
```

Every subcommand also accepts `--profile-json PATH`. The JSON file has the
read, compute and write totals, nested phase spans (seconds, heap in use at
entry and exit, heap high-water mark inside the span and per cell), counters
such as flat-cell and pass counts, the sizes of the main working buffers, and
the heap and process (peak working set or VmHWM) high-water marks. The heap
figures come from a counting global allocator in the binary.

The pipeline passes arrays between stages and writes only the requested
products. With no output paths it still computes contributing area and prints
timings. Use `-4` or `-4way` for cardinal-only PitRemove connectivity. A depression mask
value of 1 fixes the DEM elevation at that cell. By default AreaD8 propagates
edge contamination to downstream cells. Use `-nc` to disable that check, or
`--ad8-nc` to write unchecked area alongside checked `-ad8` from the same
accumulation. In `pipeline`, `-src` thresholds the primary area (checked by
default, unchecked with `-nc`) directly, even when `-ad8` is omitted.

Threshold sets stream cells to 1 where the Float32 area meets `-thresh`
and, if supplied, the raw `-mask` sample is at least zero. Other valid
cells are 0. SSA nodata propagates to the stream raster. The cutoff
defaults to 100 and is parsed in Float32 as in TauDEM.

All inputs and outputs are GeoTIFF. The first band is used. An input's
geotransform comes from the first of these that holds one, as in GDAL and C++
TauDEM: `<input>.aux.xml`, the TIFF tags, a world file beside the input (`.tfw`,
`.tifw` or `.wld`). Without tags, an invalid, incomplete or unreadable sidecar
or a MapInfo `.tab` registration is an error. With tags, an incomplete or
unreadable `.aux.xml` is ignored, as in GDAL. Outputs carry the geotransform in their tags.

Output nodata values are `-3e38` for Float32 fel, `-32768` for Int16 p and
src, and `-1` for Float32 sd8 and ad8. D8 direction is 1 east, increasing counterclockwise.
Slope is measured on the original filled surface before flat routing.
Output uses tiled Deflate with automatic BigTIFF selection. Float32 DEMs use
Terrio's caller-buffer read when the source and codec support it. For a strip
over Terrio's 256 MiB decoded-chunk limit, TauDEM requests smaller windows and
uses Terrio's row-based decoder when available. Compressed strips may be
decoded from the start for each window. For trusted inputs that still hit the
limit, set `TERRIO_TIFF_MAX_CHUNK_BYTES` to at least the largest decoded block.

The raster tools, `pipeline`, and `delineate` accept `--mode auto|in-memory|tiled`, `--max-memory
BYTES` (such as `4G` or `512M`; default the smaller of 65% of Terrio's
`usable_memory()` and 75% of available memory), `--tile-size CELLS` and
`--scratch-dir DIR` (default the system temporary directory). These tools run out of core with `--mode tiled` and match in-memory raster
samples cell for cell. The standalone `streamnet` command runs in memory. `--mode auto`, the default,
runs tiled when the in-memory estimate exceeds the budget or the raster
passes the in-memory limit of 4,294,967,295 cells, and prints its choice.
The estimate is 48 MiB plus a measured peak per cell: PitRemove 6.5 bytes
(7.5 with `-depmask`), D8FlowDir 10, AreaD8 7.5 and the pipeline 10
(measured on Muncie, Spring Creek, the RAS 7.0 mosaic and ELC; see
`docs/rust-port/STREAMING.md` section 6.2). Threshold reserves 6 bytes
per cell or 10 with a mask. An explicit tile side can be
16 through 4096 if the working buffers and perimeters fit the budget.

The tiled pipeline is fused (`taudem_fast::pipeline_tiled`): the DEM is read
once, PitRemove hands each filled tile with its exact one-cell halo
straight to D8FlowDir, D8FlowDir's final directions go to AreaD8 through
the tile cache, and requested outputs are written by background tile
writers. The final area tile can feed both area outputs and Threshold. All stages share one tile grid, one tile
cache and one budget. The planner divides `--max-memory` between the
workers' buffers, the tile perimeters and graphs, the writers, a process
reserve and the cache (at most half the budget). It takes the smallest
tile side of 512, 1024 and 2048 that fits the budget with every thread
working, at most 8,192 tiles and an eighth of the budget left for the
cache; budget beyond that enlarges the cache, never the tiles, so a larger
`--max-memory` is not slower (small tiles keep each worker's data in the CPU
caches). Under tight budgets it halves the side from 2048 until the workers
fit. Tiles beyond the cache are compressed in
RAM and then spilled to `--scratch-dir`. On ELC (1.1 billion cells) the
fused pipeline takes 72 to 90 s with a 1.5 GiB peak working set at
`--max-memory 2G` (2.6 GiB at `4G`), against 68 to 96 s and 9.7 GiB in
memory, on 8 threads of a shared workstation.

Tiled PitRemove reads a halo around each tile, retains local fills and
watershed labels in the budgeted `TileStore`, and writes the result as a
sparse tiled GeoTIFF. The `pitremove_tiled::PitRemovePlan` library API takes a
window reader and returns a solved flood. `SolvedPitRemove::emit` supplies
filled cores and their exact one-cell halos directly to a concurrent
consumer. The library's `tiling` module holds the shared infrastructure
(tile geometry, a three-tier tile store under a memory budget, tile border
tables, a background GeoTIFF tile writer, and the worker threads); see
`docs/rust-port/STREAMING.md` section 3.

Tiled AreaD8 (`taudem_fast::area_tiled`) follows Barnes (2017),
[doi:10.1016/j.envsoft.2017.02.022](https://doi.org/10.1016/j.envsoft.2017.02.022):
each tile is accumulated alone, the tiles' perimeter exits form a graph
solved with exact integer counts, and a second pass injects each tile's
solved inflows. Its output equals in-memory `aread8` bit for bit, including
the `f32` rounding of TauDEM's sums once a mainstem passes 2^24 cells: the
few exits past that are recomputed in TauDEM's summation order from the
tiles that hold them. `--exact-area` (tiled only) instead writes exact
counts rounded once to `f32`, which differ from TauDEM above 2^24. The
module documentation gives the exactness argument. The direction tiles are
kept compressed in the tile store between passes and spill to
`--scratch-dir` beyond the budget.

Striped GeoTIFFs (whole rows per block, as Spring Creek's LZW strips) are
read for tiles from full-width bands, each decoded once per row of tiles;
the bands are charged to the budget.

The in-memory implementation supports up to 4,294,967,295 cells, subject
to available memory. The kernels are also available through the library.
AreaD8 outlet filtering (`-o`) and weight grids (`-wg`) and D8FlowDir
imposed directions (`-sfdr`) are future work.

## Areas on a geographic CRS

In degrees, C++ TauDEM's `areadinf` counts one cell width per cell instead of
the cell's area, and its `streamnet` gives every cell the area of the middle
row's cell ([details](../docs/upstream-behavior.md)). `areadinf`,
`pipeline --dinf` and `streamnet` keep those values by default and print a
warning on stderr; the exit code stays 0.

`--geodesic-area` uses each cell's true area on the WGS84 ellipsoid, whatever
the datum, summed in Float64:

- `areadinf` and `pipeline --dinf` divide the contributing area by the cell's
  width across the flow: the east-west size for flow to the north or south, the
  north-south size for flow to the east or west, and
  `sqrt((dx sin a)^2 + (dy cos a)^2)` for flow angle `a`. The result is in
  metres and equals TauDEM's definition on square cells. In-memory and tiled
  runs give the same samples.
- `streamnet` sums the areas along `-p`, in square metres. `-ad8` must
  be the plain cell count of the same `-p`; an area computed with weights or
  outlets is an error. Float32 counts above 2^24 are
  rounded, so there it must only be between 2^24 and twice the count. An
  `-ad8` nodata cell on a stream keeps its negative value. Expect 12 more bytes
  of memory per cell.

The other outputs do not change. On a projected CRS that preserves area (next
section) the option changes nothing. It needs a north-up grid with no cell edge
past a pole. It refuses a raster without a CRS, a geographic CRS not in degrees,
a projected CRS that does not preserve area, any other CRS that is not projected
(geocentric, rotated pole, vertical, engineering), and `areadinf -wg`, whose
weights replace the cell size.

## Areas on a projected CRS

Every area on a projected CRS is planar: `|dx * dy|` in the CRS's unit. That is
the area on the ground in State Plane and UTM zones (within 1% in their areas of
use) and in equal-area CRSs, but not in Web Mercator, where it is 2.2 times the
true area at 48 degrees of latitude.

taudem-fast measures the ratio of planar to ground area on the CRS's own
ellipsoid at nine points of the grid: its corners, edge midpoints and centre. If
any of them is more than 2% off:

- `delineate`, `polygonize`, `--geodesic-area` and `pipeline --cog-dir` without
  `--cell-area-sqft` stop with `CRS_OR_UNITS_UNVERIFIED` and give the ratio.
- `areadinf`, `pipeline --dinf` and `streamnet` write C++ TauDEM's planar areas
  and print a warning on stderr; the exit code stays 0.
- `pipeline --cell-area-sqft` prints a warning if the given area is more than 2%
  off the true area of any of the cells.

`--cell-area-sqft` is always used as given. A geographic DEM gives a warning too.
On a DEM that passes the check, or that cannot be checked (no CRS, a local one,
coordinates outside the projection), any value is used without a message.

The projection's name does not matter. Web Mercator passes up to about 6.6
degrees from the equator. A Mercator whose latitude of true scale is at the site
passes too, and a State Plane zone used far outside its state does not. A
projection that taudem-fast cannot evaluate counts as unverified. That affects a
few rare projection methods when the DEM has WKT without an EPSG code; assign the
code to the DEM. `edge-qa` and `aread8` count cells and accept any CRS that they
did before.

## Distance down to the stream and HAND

`dinfdistdown` ports TauDEM's DinfDistDown. From each cell it follows the
D-infinity flow split down to the first stream cell (`src >= 1`) and reports
the horizontal length (`h`), vertical drop (`v`), Pythagoras combination of
the two (`p`) or surface length (`s`), combined over the split flow as the
proportion-weighted average (`ave`), maximum or minimum. `-m` takes the two
words in either order; the default is `ave h`. `-m ave v` is Height Above
Nearest Drainage (HAND), the input to HAND flood inundation mapping. `-fel` is
required for `v`, `p` and `s`. `-wg` weights the horizontal step; like C++
TauDEM, `v` ignores it. `-nc` keeps cells whose path leaves the grid or meets
nodata. Output nodata is TauDEM's `MISSINGFLOAT` (-3.4028235e38). A path that
leaves the grid or ends without meeting the stream gives nodata; angles that
contain a cycle are an error (see [Cyclic flow directions](#cyclic-flow-directions)).

In memory the command runs on `RAYON_NUM_THREADS` threads without global
steps: a cell is computed as soon as the last cell it drains to is done, and
busy threads hand work to idle ones. The result does not depend on the thread
count. The in-memory working set is 26 to 42 bytes per cell, by method, plus
48 MiB. `--mode auto` (the default) runs in memory when that estimate fits the
budget (`--max-memory`) and the raster has at most 2^32 - 1 cells, and tiled
otherwise; `--mode in-memory` refuses a raster over the budget.

`--mode tiled` keeps the inputs, the per-cell states and the results as tiles
in a cache bounded by the budget, which spills to `--scratch-dir`; only the
tile perimeters stay outside it. Each tile settles the cells it can, publishes
its perimeter results, and is visited again when a neighboring tile publishes
a result one of its waiting perimeter cells needs. Every cell is computed by
the same per-cell code from the same final values of the cells it drains to,
so tiled output is bit-identical to in-memory output for every `-m`
combination, with and without `-nc` and `-wg`, at every tile size and thread
count; a cycle gives the same error (cell count and first cell). On a
100-million-cell synthetic DEM, `-m ave v` held a peak working set of 327 MiB
under `--max-memory 512M` and 639 MiB under `1G`, against 2,189 MiB in memory
(`bench/results/dinfdistdown-tiled-2026-12.md`). It matches C++ TauDEM 5.5.0 bit for
bit for every `-m` combination, with and without `-nc` and `-wg`, against C++
runs at 1 and 4 MPI ranks (`bench/results/dinfdistdown-hand-2026-12.md`), and
at every thread count tested, 1 to 32
(`bench/results/dinfdistdown-parallel-2026-12.md`).

## Catchment polygons, GeoParquet and coverage QA

```text
taudem-fast polygonize -w catchment_labels.tif -fel filled_dem.tif -checked d8_area_checked.tif
                     -net streams.shp -o DIR
                     [--parent-domain POLYGONS [--subject-area POLYGONS]] [--no-edge-check]
                     [--flow-direction-method d8|dinfinity] [--band-rows ROWS]
                     [--subcatchments PATH] [--streams PATH] [--outlets PATH] [--qa PATH]
taudem-fast edge-qa    -fel filled_dem.tif -checked d8_area_checked.tif -qa qa.json
                     [--parent-domain POLYGONS [--subject-area POLYGONS]] [--no-edge-check]
```

`polygonize` replaces fim-commander's `read_taudem_outputs` normalization
(`rasterio.features.shapes()` + `geopandas.dissolve()`), the GeoParquet
writes and `delineation_edge_qa` of `write_delineation_artifacts`. It writes
`subcatchments.geoparquet`, `streams.geoparquet`, `outlets.geoparquet` and
`qa.json` into `DIR`. A cell belongs to a catchment when the filled DEM is
not nodata and its label is not nodata and at least zero (label 0 is TauDEM's
first link). Each label's 4-connected regions are dissolved into one
`Polygon` or `MultiPolygon` (`taudem_fast::polygonize`, the specification is
`docs/rust-port/SCOPE-DELINEATE.md` section 2.2): vertices are grid corners
mapped as GDAL maps them, `(gt0 + c * gt1) + r * gt2`, rings keep only
turning vertices, diagonal contacts are pinch points, and `area_sqmi` is
GEOS's polygon area in CRS units times `ft_per_unit^2 / 5280^2`. A catchment
is `edge_contaminated` when any of its cells is valid DEM where the checked
area is nodata. Every label needs a stream (`LINKNO`), as in fim-commander.

The outputs have fim-commander's columns, order, Arrow types (DBF integers
narrower than 10 digits stay `int32`, as pyogrio reads them) and pandas
metadata, Snappy pages with dictionaries and chunk statistics, and GeoParquet
1.1 `geo` metadata whose `crs` is the PROJJSON GeoPandas records (the
raster's, read from its WKT; for streams the `.prj`'s EPSG definition).
`qa.json` is byte for byte the file Python writes on Linux (sorted keys,
two-space indent). Area-of-interest polygons (GeoParquet, GeoJSON or
shapefile) must already be in the DEM's CRS: fim-commander reprojects them
with pyproj and writes them in DEM CRS. They are burned as GDAL's
`all_touched` rasterizer burns them (`taudem_fast::aoi`, adapted from
terrio's MIT port of GDAL), one band of rows at a time.

The raster is read once, in bands of vertex rows traced in parallel; only
corners and the links of runs crossing band seams are kept (about 8 bytes
per corner), so no full-grid buffer is held. A band needs its rows and the
row above, so the tracer also serves out-of-core tiles. `--band-rows` sets
the band height (default about four bands per thread, at most 16 MiB of
labels each); the output never depends on it. `--mode`, `--max-memory` and
`--tile-size` do not apply to these subcommands.

`bench/polygonize_parity.py` runs fim-commander's Python path and
`taudem-fast polygonize` on the same inputs and applies the canonical gate
(see `bench/README.md`).

## COG products for fim-commander

`pipeline --cog-dir DIR` also writes the four Float32 Cloud Optimized
GeoTIFFs that `fim-commander`'s `taudem-delineate` stage writes with
rasterio (`write_delineation_artifacts` in `methods/rog/delineate.py`):
`filled_dem.tif`, `flow_direction.tif` (D8 codes 1..8),
`flow_accumulation_sqmi.tif` (the primary area, checked unless `-nc`, in
square miles) and `edge_contamination.tif` (1 where the DEM is valid and
the checked area is nodata, 0 elsewhere on the DEM). Nodata is -9999 in
all four. The square miles per cell are `|a * e| * (metres per unit /
0.3048)^2 / 5280^2` from the geotransform and the projected CRS's linear
unit, as `delineate.py` computes them; `--cell-area-sqft` overrides the
cell area, and is needed when the DEM has no projected CRS. The area is
multiplied in double precision and rounded once to
Float32, as NumPy computes `accumulation_sqmi` on a masked array.

The files follow GDAL's COG defaults, which rasterio's `driver="COG"`
uses: LZW without a predictor, 512 x 512 tiles, overviews by halving down
to one tile with GDAL's default resampling, BigTIFF only when needed,
`AREA_OR_POINT=Area`. Pixel values and nodata masks equal rasterio's
(1.5.2 with GDAL 3.12.2) at full resolution and at every overview level
on Spring Creek, and the files pass rio-cogeo's and GDAL 3.13's COG
validators; only their sizes differ by under 2% (terrio's LZW encoder);
`bench/cog_compare.py` compares them. The `cog` library module
(`taudem_fast::cog`) holds the conversions, `CogFile` (rows from the top)
and `CogTiles` (tiles in any order), for the fused `delineate` command.

In memory each product is written from the whole grids in 512-row slabs
(the filled grid before flat routing reuses it; a bit per cell keeps the
DEM's valid cells for edge contamination). Tiled, Pass B and Pass E run
in row-major order, filled elevations stream from Pass B, directions
from Pass D and areas from Pass E, each COG on a background writer thread
that overlaps the following passes; edge contamination waits compressed
in the tile cache and is written last. A writer holds about eight 512-row
slabs of the raster (0.5 GiB at 36,000 columns), charged to
`--max-memory`; the tiled delineation planner allows two writers where the budget can
support them. It can overlap writers with network and polygon output.
[Final COG measurements](../bench/results/cog-tail-final-2026-12.md)
Tiled and in-memory COGs matched byte for byte in the reported tests.

## Fused delineation for fim-commander

```text
taudem-fast delineate -z DEM --out DIR (--stream-area-sqmi SQMI | --thresh CELLS)
                    [--emulate-ranks N] [--no-edge-check]
                    [--flow-direction-method d8|dinfinity]
                    [--parent-domain POLYGONS [--subject-area POLYGONS]]
                    [--write-native-rasters DIR] [--receipt-json PATH] [--profile-json PATH]
                    [--input-digest PATH=SHA256HEX]...
                    [--mode auto|in-memory|tiled] [--max-memory BYTES] [--max-memory-hard BYTES]
                    [--tile-size CELLS] [--scratch-dir DIR]
```

`delineate` replaces fim-commander's whole `taudem-delineate` stage: the MPI
chain `build_taudem_commands` plans (PitRemove, D8FlowDir, AreaD8 checked and
`-nc`, Threshold, StreamNet) and the Python normalization of
`read_taudem_outputs` and `write_delineation_artifacts`. It reads the DEM once
and passes arrays between the stages, and writes into `--out` what
`write_delineation_artifacts` writes there: `filled_dem.tif`,
`flow_direction.tif`, `flow_accumulation_sqmi.tif` and
`edge_contamination.tif` (the COGs of `pipeline --cog-dir`),
`subcatchments.geoparquet`, `streams.geoparquet`, `outlets.geoparquet` and
`qa.json` (those of `polygonize`).

* `--stream-area-sqmi` converts the area to cells as `execute_taudem` and
  `build_taudem_commands` do (with rasterio's US survey foot,
  0.30480060960121924 m, where the WKT has it rounded): `spacing = |a| * (metres_per_unit / 0.3048)`,
  `threshold = sqmi * 5280^2 / spacing^2` in double precision, formatted with
  `format(threshold, ".17g")` and read as Float32 like TauDEM's Threshold.
  `--thresh` gives the cell count directly.
* `--emulate-ranks` (default 8, fim-commander's `mpi_ranks`) numbers the
  links, and orders the stream records, as `mpiexec -n N streamnet` does.
* `--no-edge-check` accumulates, thresholds and maps the unchecked area
  (AreaD8 `-nc`); edge flags and QA still use the checked area. One dual
  AreaD8 accumulation gives both areas.
* `--parent-domain` and `--subject-area` are the polygons of
  `delineation_edge_qa`, already in the DEM's CRS (as for `polygonize`).
* `--write-native-rasters DIR` also writes the files the C++ chain leaves in
  its output folder, with the same values: `filled_dem.tif`, `d8.tif`,
  `d8_slope.tif`, `d8_area_cells.tif`, `d8_area_checked.tif`,
  `stream_mask.tif`, `original_strahler_order.tif`, `catchment_labels.tif`,
  `streams.shp` (with `.shx`, `.dbf`, `.prj`), `stream_tree.dat` and
  `stream_coordinates.dat` (fim-commander's HUC8 clip reads them). When `DIR`
  is `--out`, the filled DEM's COG keeps the name `filled_dem.tif`, as in
  fim-commander's folder, and the native filled DEM is not written.
* `--receipt-json` records the version, the source revision and the locked
  terrio revision, the inputs' sizes and SHA-256 (hashed on a background
  thread), the parameters (including the threshold's text and Float32
  value), counts (stream cells, links, catchments), the outputs' sizes, each
  stage's seconds and heap high-water mark (writes that overlap later
  stages are marked `background`) and the process's peak working set.
* `--input-digest PATH=SHA256HEX` supplies the receipt with a SHA-256 already
  computed by the caller. Repeat it for the DEM, parent domain or subject
  area as needed. Each path must match an input file, and each digest must
  have 64 hexadecimal digits. The receipt records `digest_source` as
  `caller` for supplied digests and `computed` for files it hashes itself.
* `--flow-direction-method dinfinity` uses TauDEM 5.5.0's double-precision
  facets to map the flow angle in radians and the specific catchment area
  in square miles. Edge contamination, catchment edge flags, and QA use the
  checked D-infinity area in both edge modes. Threshold, StreamNet and
  catchment labels use D8. Native output adds `dinf.tif`, `dinf_slope.tif`,
  `dinf_area.tif`, and `dinf_area_checked.tif`. The primary area follows
  `--no-edge-check`, while `dinf_area_checked.tif` always uses edge checking.
  This option works with `--mode in-memory` and `--mode tiled`. The
  standalone `dinfflowdir` and `areadinf` commands also support tiled mode.

In memory, the stages run in order and each whole grid is dropped after its
last consumer. The products are written one after another on a background
thread while the next stage computes (terrio's COG writer builds overviews
on its calling thread), and StreamNet and the polygonizer run while the
area products are written. Writing them all at once was faster on Spring
Creek but twice as slow on ELC, where the writers competed for the thread
pool and memory bandwidth. StreamNet needs the filled elevations only at stream cells, which
are known after AreaD8, so the filled grid is kept LZ4-compressed in 64-row
bands (about 1.2 bytes per cell on Spring Creek) while flat routing reuses
it as scratch. The run peaks at about 11 to 12 bytes per cell plus the
COG writers' row buffers: ELC (1.14 billion cells) at 12.5 GiB, Spring
Creek (55.5 million cells) at 0.86 GiB.

`--mode tiled` plans PitRemove, D8FlowDir, AreaD8 and Threshold using
`--max-memory`. Directions, coverage and watershed labels use the spill
cache in `--scratch-dir`. After Pass E counts the Threshold hits, the planner
estimates memory for the sparse stream graph and watershed labelling. The
polygonizer accounts for full-width bands and charges the corner graph as
it traces the catchment boundaries. These stages can raise their budget to
`--max-memory-hard`, which defaults to twice the requested cap. Set both
limits equal to keep a fixed budget. An estimate above the hard limit reports
the required bytes. The CLI warns on stderr when it raises the budget, and
the profile and receipt record `memory_budget_raise` with `requested_bytes`,
`effective_bytes` and `reason`. `--mode auto` uses the requested cap to select
the execution mode. See the [tiled planner and parity results](../bench/results/wp-d7b-tiled-delineate-2026-12.md).

`bench/delineate_e2e.py` runs the legacy stage (C++ TauDEM under MPI, or the
separate taudem-fast commands, then fim-commander's Python) and `delineate` on
one DEM and compares every output with the gates of `cog_compare.py` and
`polygonize_parity.py`, native rasters bit for bit
(`bench/results/wp-d5-delineate-2026-12.md`).

## Memory and threads

Every stage runs on all `RAYON_NUM_THREADS` workers, and outputs were verified
cross-thread exact across `1–8` threads on the five benchmarked public DEMs. On
an 8+ core host, `RAYON_NUM_THREADS=6` is typically the best single-job balance
of speed and efficiency (`88%–91%` of 8-thread fused-pipeline speed at
`65%–83%` parallel efficiency on `36 M–608 M` LiDAR terrains, with flat fused
pipeline peak working set across `1–8` threads). As a practical heuristic
(concurrent batches were not directly benchmarked), `RAYON_NUM_THREADS=4` is
typically preferred for concurrent multi-terrain batches on shared machines or
small (`< 5 M`-cell) DEMs. These recommendations are typical, not universal — see
[bench/results/2026-12-04-thread-scaling.md](../bench/results/2026-12-04-thread-scaling.md)
for per-tool scaling across all seven ported commands. The in-memory pipeline peaks at
about 9 to 10 bytes per cell, during flat routing: the filled grid (4),
directions (1), both flat increment fields packed in one 32-bit word per cell
(4), and the search frontiers. PitRemove holds the grid, 16-bit tile labels
(2) and small per-tile buffers; AreaD8 holds directions, a state byte and the
area grid (6). The CLI streams sd8 to disk in row blocks before routing flats
and then reuses the filled grid as the flats' artificial surface, so neither
needs its own grid. Flat increments use 16-bit halves. A pass whose
breadth-first distance inside a flat would exceed 65,533 cells repeats with
32-bit halves (8 bytes per cell). Every pass after the first uses the levels of
the one before as elevations; they are stored exactly in the 4 bytes of an
elevation, up to level 2,130,706,431, beyond which the run stops with an error.

Tiled runs stay within `--max-memory`. Their tile loops run on plain worker
threads (`tiling::workers`), one per Rayon thread, never as Rayon jobs, so a
GeoTIFF read inside a tile cannot start further tiles on the waiting thread.

## Cyclic flow directions

`aread8` and `areadinf` refuse directions or angles that contain a cycle (cells
that drain back to themselves), in memory and tiled, before writing an area.
The error gives the number of cells and the first one's column and row: for D8
the cells on cycles, for D-infinity the cells on or downstream of one. C++
TauDEM leaves these cells nodata and exits 0. `d8flowdir` and `dinfflowdir`
are not known to produce cycles; they can come from edited rasters or other
software. A D8 code 0 is not a cycle: as in C++, the cell southeast of it and
everything downstream stay nodata.

`dinfdistdown` refuses angles that contain a cycle the same way, before
writing a distance. It works from the stream up, so the error counts the cells
on a cycle or draining into one, including a cell that splits its flow between
the stream and a cycle. A stream cell ends every path: a cycle through a
stream cell is not a cycle. A path that leaves the grid, meets nodata or a cell
with no flow angle, or never meets the stream is not a cycle either; it gives
nodata, as in C++. In the library, `distdown::try_dinf_dist_down`,
`try_dinf_dist_down_sequential` and `distdown_tiled::try_dinf_dist_down_tiled`
return `FlowCycle::DinfDistDown`;
`dinf_dist_down` keeps C++'s silent nodata.

## Algorithm sources

- PitRemove implements improved Priority-Flood with a FIFO for flooded cells.
  See Barnes, Lehman & Mulla (2014), [doi:10.1016/j.cageo.2013.04.024](https://doi.org/10.1016/j.cageo.2013.04.024).
  Outlet and mask rules follow TauDEM's `src/flood.cpp`. Large grids are
  flooded in parallel on tiles (512 cells square by default) whose perimeter
  cells carry labels, and the per-tile spill graphs are joined as in Barnes
  (2016), [doi:10.1016/j.cageo.2016.07.001](https://doi.org/10.1016/j.cageo.2016.07.001):
  each tile keeps a minimum spanning forest of its label adjacencies, a
  Kruskal pass over all tiles gives each label its spill elevation, and every
  cell ends at the higher of its tile fill and its label's spill elevation.
  Filling to the lowest spill elevation has one answer, so the tiled and
  whole-grid floods agree on every value. They can differ only in the sign of
  a filled zero, since -0.0 and 0.0 compare equal; when the DEM contains -0.0,
  a final pass assigns each filled zero the sign the whole-grid flood writes.
  `pit_remove_with_tiles` selects the tile side, or the whole-grid flood with 0.
- D8FlowDir and AreaD8 follow TauDEM's `src/d8.cpp`, `src/aread8.cpp` and
  `src/commonLib.cpp` by David Tarboton and contributors. The flat resolver
  computes TauDEM's Garbrecht–Martz increments as breadth-first distances
  instead of repeated scans, with level-synchronous parallel searches; the
  distances, and so the directions, do not depend on visit order. The
  crossing rule is checked in parallel and only crossing cells, and cells
  whose north or west neighbor then changes, are revisited in row-major order.
  AreaD8 walks downstream from headwater cells in parallel; the walk that
  completes a cell's last upstream neighbor sums it, adding upstream areas in
  TauDEM's fixed neighbor order, so the sums are identical for any schedule.
- Tiled D8FlowDir (`d8_tiled`) routes each tile's flats that stay inside it
  in the tile, and the flats that reach a tile edge pass by pass across
  tiles: TauDEM's two increment fields are completed by label-correcting
  relaxation over tile perimeters, and every pass uses the raster-wide
  highest levels the in-memory resolver uses. The module documentation and
  `docs/rust-port/STREAMING.md` section 2.3 give the exactness argument.
- The fused tiled pipeline (`pipeline_tiled`) composes the three tiled
  stages on one tile grid; each stage receives exactly the inputs its
  standalone tiled form reads, so the composition is exact
  (`docs/rust-port/STREAMING.md` section 2.5).

## Tests for tiled stages

`tests/support/` generates the tiling-boundary fixtures of
`docs/rust-port/STREAMING.md` section 6.1 for a tile size and provides
`assert_tiled_matches_in_memory`; include it with `mod support;`.
`tests/pipeline_tiled.rs` checks the fused pipeline's four outputs on the
whole suite at T = 16, 17 and 32 and 1 and 8 threads, with a spilling cache
and in wavefront order.
`cargo test --release --test adversarial -- --ignored` also runs the
17.6-million-cell AreaD8 ramp, and `cargo test --release --test area_tiled
-- --ignored` checks tiled AreaD8 on it. To check the background writer's GeoTIFFs
with GDAL, run `TAUDEM_GDAL_CHECK_DIR=DIR cargo test --test async_writer`,
then `python tests/gdal_readback.py DIR` with GDAL's Python bindings.
`cargo run --release --example tile_codec_bench -- DEM.tif [TILE]` reports
the tile codec's compression ratios and speeds on a Float32 DEM.
