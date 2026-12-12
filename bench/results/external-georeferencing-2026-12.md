# External georeferencing (#14) parity

taudem-fast takes an input's geotransform from `<input>.aux.xml`, the TIFF
tags or a world file, in that order (see `rust/README.md`). This report
compares the geotransform taudem-fast writes with the one GDAL reads and the
one C++ TauDEM writes, for the same inputs.

References: GDAL 3.12.1 (through rasterio) and C++ TauDEM 5.3.7
(`PitRemove.exe` from the Windows installer). taudem-fast was this branch,
built with `cargo build --release --locked` on Windows 11 x64.

## Sidecar variants

Each case is an 8 x 8 Float32 DEM (EPSG:5070, 10 m cells unless noted),
written with rasterio and then given the sidecar(s) listed. Each engine ran
`pitremove -z in.tif -fel out.tif`. A result matches when the output
geotransform equals GDAL's for the input exactly (`atol = 0`).

| Case | Input | GDAL | C++ 5.3.7 | taudem-fast before | taudem-fast |
|---|---|---|---|---|---|
| `tfw` | `PROFILE=BASELINE`, `TFW=YES` | 10 m grid | match | (0, 8) north-up | match |
| `pam_only` | `PROFILE=BASELINE` (`.aux.xml` only) | 10 m grid | match | (0, 8) north-up | match |
| `tifw`, `wld`, `upperTFW` (`.TFW`), `Tfw_mixed` (`In.Tfw`) | world file under another GDAL name | 10 m grid | match | (0, 8) north-up | match |
| `tiff_tfw`, `tiffw` | `.tiff` input with `.tfw` / `.tiffw` | 10 m grid | match | (0, 8) north-up | match |
| `bad_then_wld` | invalid `.tfw`, valid `.wld` | 10 m grid | match | (0, 8) north-up | match |
| `comma` | world file with decimal commas | 10 m grid | match | (0, 8) north-up | match |
| `southup` | world file, positive row step | south-up grid | match | (0, 8) north-up | match |
| `rotated` | world file with rotation terms | rotated grid | match | (0, 8) north-up | match |
| `awkward` | world file, 1/3 m cells, 9-decimal origin | as written | match | (0, 8) north-up | match |
| `geographic` | EPSG:4326, 1/3 arc-second, `TFW=YES` | as written | match | (0, 8) north-up | match |
| `pam_vs_tfw` | `.aux.xml` and a different `.tfw` | `.aux.xml` | match | (0, 8) north-up | match |
| `internal_vs_tfw`, `internal_badtfw` | tags and a different or invalid `.tfw` | tags | match | match | match |
| `internal_vs_pam` | tags and a different `.aux.xml` | `.aux.xml` | match | tags (differs) | match |
| `awkward_internal` | tags only, 1/3 m cells | tags | match | match | match |
| `none` | identity geotransform, which GDAL writes to `.aux.xml` | identity | match | (0, 8) north-up | match |
| `bad_tfw` | invalid `.tfw`, no tags | identity | match | (0, 8) north-up | error, no output |
| `tab` | MapInfo `.tab` registration, no tags | 10 m grid (from control points) | match | (0, 8) north-up | error, no output |

"(0, 8) north-up" is the grid taudem-fast gives a GeoTIFF with no
geotransform: 1 x 1 cells with the top-left corner at (0, number of rows), here (0, 8). "Identity" is
GDAL's default, the top-left corner at (0, 0) and rows going down in y. A
GeoTIFF with no tags and no sidecars gives (0, 8) north-up before and after
this change.

Summary: C++ matches GDAL in 22 of 22 cases. taudem-fast matches in 20 of 22
and refuses the other 2 by design. Before this change it matched in 3. Both
refusals are cases where continuing would put the output on a grid other than
the one the user intended.

## Incomplete `.aux.xml`

Here `.aux.xml` holds only `<PAMDataset><GeoTransform>0,1,0,0,0,-1`, with
no closing elements. GDAL does not load the file.

| Input | GDAL | C++ 5.3.7 | taudem-fast |
|---|---|---|---|
| tagged 10 m GeoTIFF | tags | tags | tags |
| GeoTIFF without tags or world file | identity | identity | error, no output |

An `.aux.xml` that cannot be read (locked, on Windows) beside a tagged
GeoTIFF leaves the tags in use. This is covered by
`rust/tests/external_georeferencing.rs`.

## Full chain on real DEMs

Logan (`Input/Base/logan.tif`) and enogeo (`Input/Geographic/enogeo.tif`)
from TauDEM-Test-Data were rewritten with `PROFILE=BASELINE, TFW=YES`, so
their geotransforms were only in `.tfw` and `.aux.xml`. Each step's output
was rewritten the same way before the next step read it. The steps were
pitremove, d8flowdir, aread8, dinfflowdir, areadinf, threshold,
dinfdistdown `-m ave v` and streamnet. C++ ran at one MPI rank. It was a
source build with double-precision D-infinity slopes (MinGW-w64 GCC, GDAL
3.13.0), and 5.3.7 for dinfdistdown. The stream threshold was 200 cells.

For both DEMs, every output raster had the same cells, nodata, geotransform
and CRS as C++ (Logan 1,635,100 cells, enogeo 603,460 cells per raster, 0
differing). `tree.dat`, `coord.dat` and `net.shp` were byte-identical to
StreamNet 5.3.7 run on the same inputs. The source build's `coord.dat`
differs from 5.3.7 itself, so 5.3.7 is the reference for those files.

## TauDEM-Test-Data parity

`bench/parity.py run --rtol 0` over the ported tools gave the same result for
every step before and after this change. Its inputs carry their
georeferencing in tags.
