# COG output (WP-D4): parity with fim-commander's rasterio COGs

`taudem-fast pipeline --cog-dir DIR` writes the four Float32 COGs of
`fim-commander`'s `taudem-delineate` stage (`write_delineation_artifacts`,
`methods/rog/delineate.py`): `filled_dem.tif`, `flow_direction.tif`,
`flow_accumulation_sqmi.tif`, `edge_contamination.tif`, nodata -9999.
The library API is `taudem_fast::cog` (conversions, `CogFile`, `CogTiles`) with
`pipeline_tiled::pipeline_tiled_in`, `PipelineOptions::row_major` and
`PipelineSinks::{directions, edge}` for the fused `delineate` command.

Machine: Windows 11 workstation, i9-11900KF (8 cores), 64 GB, NVMe scratch;
6 threads. Reference: rasterio 1.5.2 (bundled GDAL 3.12.2), NumPy 2.5.5,
`accumulation_sqmi` imported from the fim-commander checkout. Validators:
rio-cogeo 7.0.4 `cog_validate` and GDAL 3.13.3's
`validate_cloud_optimized_geotiff --full-check=yes` (QGIS 4.2.3).

## Spring Creek (7,836 x 7,088 = 55.5 M cells, ftUS)

`bench/cog_compare.py reference` builds the four COGs from taudem-fast's plain
`fel`, `p` and `ad8` GeoTIFFs (bit-identical to C++ TauDEM) exactly as
`delineate.py` does; `compare` checks every level bit for bit.

| product | full resolution | overviews (2x..32x) | nodata mask | profile | validators | bytes (rasterio / taudem-fast) |
|---|---|---|---|---|---|---|
| filled_dem | EXACT 55,537,740 | 5 levels EXACT | 0 mismatches | identical | both valid | 136,842,913 / 136,922,683 |
| flow_direction | EXACT | 5 levels EXACT | 0 | identical | both valid | 62,890,176 / 62,887,643 |
| flow_accumulation_sqmi | EXACT | 5 levels EXACT | 0 | identical | both valid | 92,298,403 / 92,312,825 |
| edge_contamination | EXACT | 5 levels EXACT | 0 | identical | both valid | 3,432,767 / 3,371,288 |

The same holds with the edge check disabled (`-nc`: square miles from the
unchecked area, edge contamination from the checked one, as fim-commander's
`d8_area_cells` / `d8_area_checked`). In-memory and tiled (`--tile-size` 512,
1024) runs produce byte-identical files. "Profile" compares driver, data type,
nodata, 512 x 512 blocks, LZW, no predictor, `LAYOUT=COG`, pixel interleave,
overview factors, `AREA_OR_POINT=Area`, classic TIFF vs BigTIFF, CRS and
transform. Only file sizes differ, by up to 1.8% (terrio's LZW encoder and
tile layout bytes); the consumer reads pixels, so this is harmless.

**Float32 arithmetic.** `accumulation_sqmi` multiplies a *masked* Float32
array by a Python float. `numpy.ma` wraps the float as a 0-d float64 array, so
NEP 50's weak-scalar rule does not apply and the product is float64, cast to
Float32 by the write. A first version that multiplied in Float32 differed by
one ulp in 1.6 M of 55.5 M cells; taudem-fast now computes
`f32(f64(area) * cell_area_sqft / 5280²)`.

## ELC (35,999 x 31,635 = 1.14 B cells, ftUS)

Too large for the in-memory reference, so `cog_compare.py derive` compared
each COG strip by strip with the conversion of the plain GeoTIFFs of the same
run: all four products EXACT on all 1,138,828,365 cells, nodata masks equal,
valid COGs (rio-cogeo and GDAL 3.13), 7 overview levels (2x..128x), classic
TIFF (largest 2.47 GB). The tiled COGs at 2G, 4G and 8G are byte-identical to
the in-memory ones.

| run (`-fel -p -sd8 -ad8`, final planner) | wall s | user CPU s | peak working set |
|---|---|---|---|
| tiled `2G`, no COGs | 61.8, 60.9 | 334, 342 | 1.46 GiB |
| tiled `2G` + `--cog-dir` | 145.6 | 617 | 1.06 GiB |
| tiled `4G`, no COGs | 59.6, 59.8 | 328, 330 | 2.84 GiB |
| tiled `4G` + `--cog-dir` | 121.8 | 598 | 2.65 GiB |
| tiled `8G`, no COGs | 53.9, 53.0 | 297, 294 | 4.69 GiB |
| tiled `8G` + `--cog-dir` | 114.0 | 581 | 4.60 GiB |
| in-memory + `--cog-dir` | 133.7 (COG writes 77.3) | 478 | 9.78 GiB |

(At `2G` the COG writer's charge leaves a smaller tile cache, hence the lower
working set and more spill.)

**Where the COG time goes.** In memory each product takes 15.7-21.5 s
(about 55 M cells/s) and holds 0.41-0.54 GiB of heap while it writes:
terrio's streaming `CogWriter` compresses tiles on its thread pool, but
without a mask it computes the overview block rows (CUBIC for Float32, as
GDAL's COG driver) on the thread that gives it rows. Tiled, each streaming
product has its own writer thread that overlaps the passes that follow; one
writer at a time at `2G`, two from `4G` on ELC. With 1024² tiles that cut
ELC 4G from 159 s (writers on the worker threads) to 129 s. The remaining overhead (about 60 s
on ELC) is the serial overview computation; computing it on terrio's pool, as
the masked path already does, is the next step (a terrio change, not made
here). For comparison, fim-commander's own path reads four full grids into
NumPy and writes the COGs with GDAL's default single-threaded COG driver.

## Reproduce

```text
taudem-fast pipeline -z dem.tif -fel fel.tif -p p.tif -ad8 ad8.tif --cog-dir cogs
python bench/cog_compare.py reference --fel fel.tif --p p.tif --area ad8.tif --out ref \
    --fim-commander <fim-commander checkout>
python bench/cog_compare.py compare ref cogs --gdal-python <python with osgeo_utils>
python bench/cog_compare.py derive --fel fel.tif --p p.tif --area ad8.tif cogs
```

With `-nc`, pass the unchecked area as `--area` and a checked area
(`taudem-fast aread8 -p p.tif -ad8 checked.tif`) as `--checked`.
