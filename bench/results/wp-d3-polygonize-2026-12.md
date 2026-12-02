# WP-D3 catchment polygons, GeoParquet and coverage QA

`taudem-fast polygonize` was compared with fim-commander's Python path on CLB-08
(8 cores, shared with other agents' builds and runs). The legacy path is
`read_taudem_outputs`, `delineation_edge_qa` and `write_delineation_artifacts`
from `src/fim_commander/methods/rog/delineate.py` at fim-commander PR #677's
merge commit `1e84a8d8` (single-pass edge flags), run in a venv pinned to
fim-commander's `containers/taudem-stage/requirements.lock`: geopandas 1.2.0,
pandas 2.3.3, pyarrow 25.0.1, pyogrio 0.13.0, pyproj 3.8.0, rasterio 1.5.2
(GDAL 3.12.2), shapely 2.1.2 (GEOS 3.13.1), numpy 2.4.4.

## Gate

`bench/polygonize_parity.py` applies the canonical gate of
`docs/rust-port/SCOPE-DELINEATE.md` section 2.2 to every case:

* identical sorted `terrain_stream_id`, row for row;
* per ID `shapely.normalize(rust).equals_exact(shapely.normalize(legacy), 0.0)`;
* every Rust catchment `is_valid`;
* identical `downstream_terrain_stream_id`, `original_strahler_order`,
  `terrain_catchment_id`, `basin_id` and `edge_contaminated`
  (`assert_frame_equal(check_exact=True)`), `area_sqmi` within rtol 1e-12;
* identical column order, pandas dtypes, Arrow types and nullability, CRS
  (`gdf.crs == raster CRS`), GeoParquet `geometry_types` and `bbox`;
* `streams.geoparquet` and `outlets.geoparquet`: identical rows, order,
  attributes, dtypes and exact geometry;
* `qa.json` byte for byte (after Python's Windows CRLF is turned into the LF
  the Linux stage writes);
* each case again with `--band-rows` 1, 2, 3 and 7 (synthetic) or 64 and 1000
  (Spring Creek): all three GeoParquet tables and `qa.json` identical.

Each case runs three times: whole-grid QA, a parent polygon (slanted
quadrilateral with a triangular hole, GeoParquet), and parent plus subject
(a triangle and a rectangle as one MultiPolygon, GeoJSON), so `all_touched`
counts are compared on sloped, holed and multipart outlines.

## Results

| Case | Cells | Catchments | Result |
|---|---:|---:|---|
| 12 adversarial grids: hole touching the exterior, holes touching diagonally, checkerboard, three-level bullseye, island touching its hole at a corner, hole chain to the exterior, multipart labels with label 0, DEM nodata and `MISSINGLONG` and negative labels, full-grid label, single cell, float32 labels in US survey feet (EPSG:2278), fractional origin | 1 to 49 | 1 to 3 | Pass |
| 40 random grids (1 to 39 cells a side, up to 5 labels, background, nodata, edge cells, cell sizes 0.3 to 10) | up to 1,521 | 1 to 5 | Pass |
| 6 speckled stress grids (4-cell blocks, 15% speckle, 20 to 200 labels) | about 22,500 to 160,000 | 24 to 154 | Pass |
| 3 refusals: geographic CRS, label without a stream, no catchments | | | Both refuse with the same error code |
| TauDEM-Test-Data Base: `loganw.tif` + `logannet.shp` | 1,635,100 | 152 | Pass |
| TauDEM-Test-Data Base `-sw`: `loganw1.tif` + `logannet1.shp` | 1,635,100 | 1 | Pass |
| TauDEM-Test-Data Geographic (enogeo) | 603,460 | | Both refuse: `CRS_OR_UNITS_UNVERIFIED` |
| Spring Creek, C++ StreamNet 5.3.7 (8 ranks), 0.25 sq mi | 55,537,740 | 142 | Pass |
| Spring Creek, C++ StreamNet 5.3.7 (8 ranks), 0.01 sq mi | 55,537,740 | 5,495 | Pass |
| Spring Creek, Rust StreamNet (WP-D2), 0.01 sq mi | 55,537,740 | 5,495 | Pass |

Spring Creek inputs: the DEM was copied locally, `taudem-fast pipeline` made
`filled_dem.tif`, `d8.tif` and checked `d8_area_cells.tif` (also used as
`d8_area_checked.tif`, as fim-commander does with the edge check on) and
`stream_mask.tif` with fim-commander's square-mile threshold in cells.

### GeoParquet metadata notes (not gated)

* The `geo` metadata's `crs` PROJJSON equals GeoPandas' as JSON for
  `subcatchments` and `outlets`. For `streams` (whose CRS GeoPandas takes from
  the `.prj`, identified by GDAL as an EPSG code) it differs only in
  `base_crs.remarks`: terrio's EPSG table has no remarks text. The CRSs are
  equal (pyproj).
* Rust omits the `geo` metadata's `creator` (GeoPandas writes itself), the
  geometry field's `ARROW:extension:metadata` (the CRS copy GeoPandas adds
  beside `ARROW:extension:name`), and writes `taudem-fast` as the `pandas`
  metadata's creator. Files are `parquet-rs` rather than `parquet-cpp-arrow`.
  Compression (Snappy), dictionaries, chunk statistics, one row group, column
  order and Arrow types match.

## Spring Creek timing

Best of five runs on the shared host (other agents were building and running
concurrently, so single runs varied by up to 2x). Legacy is
`read_taudem_outputs` (raster reads, `shapes()`, `dissolve()`, joins, edge
flags) + three `to_parquet` + whole-grid `delineation_edge_qa`, in process,
excluding imports and the COG writes of `write_delineation_artifacts`. Rust is
the whole `taudem-fast polygonize` process (reads, trace, three GeoParquet
files and `qa.json`), `RAYON_NUM_THREADS` unset (8).

| Spring Creek | Legacy Python | Rust | Speedup | Peak working set (legacy / Rust) |
|---|---:|---:|---:|---|
| 142 catchments | 5.04 s (read_taudem_outputs 4.55, to_parquet 0.03, QA 0.46) | 0.74 s | 6.8x | |
| 5,495 catchments | 6.79 s (6.17, 0.17, 0.45) | 0.75 to 2.02 s | 3.4x to 9.1x | 2,056 MiB / 269 MiB |

In a quieter earlier run the 5,495-catchment case took 6.95 s against 0.75 s
(9.2x). Rust's time is mostly decoding the three compressed input rasters
(trace 0.5 to 0.9 s including reads; GeoParquet writes 0.02 to 0.2 s).

## Reproduce

```powershell
uv venv venv --python 3.12
# the `polygonize` extra's pins in bench/pyproject.toml
uv pip install --python venv/Scripts/python.exe geopandas==1.2.0 numpy==2.4.4 pandas==2.3.3 pyarrow==25.0.1 pyogrio==0.13.0 pyproj==3.8.0 rasterio==1.5.2 shapely==2.1.2
$py = "venv/Scripts/python.exe"
$args = "--rs rust/target/release/taudem-fast.exe --fim-delineate <fim-commander>/src/fim_commander/methods/rog/delineate.py --work <scratch>"
& $py bench/polygonize_parity.py $args synthetic
& $py bench/polygonize_parity.py $args testdata <TauDEM-Test-Data>
& $py bench/polygonize_parity.py $args case <dir with canonical names> --aoi --time
```

A case directory holds fim-commander's canonical names: `filled_dem.tif`,
`d8.tif`, `d8_area_cells.tif`, `d8_area_checked.tif`,
`original_strahler_order.tif`, `catchment_labels.tif` and `streams.shp`.
