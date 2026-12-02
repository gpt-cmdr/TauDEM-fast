# D-infinity delineation and tiled execution

`delineate --flow-direction-method dinfinity` uses the filled DEM for both
flow methods. D8 still supplies the stream threshold, network and labels.
D-infinity supplies the mapped angle, accumulation and edge contamination.
The accumulation conversion multiplies by feet per CRS unit and then by
contour width in feet divided by square feet per square mile. Both
multiplications use Float64, matching NumPy masked arrays, with a single
cast to Float32 for the COG. Catchment flags and QA use the checked
D-infinity mask even when the mapped and primary native area use `-nc`.

## Production reference

The fim-commander production stage image recorded in #678 uses the native
TauDEM 5.5.0 base pinned to `5616ab39cc892790c427fcea99179f69b134e70a`.
The D-infinity programs in that image use the double-precision facet
arithmetic introduced in `a6ba0f5`. The D-infinity flow and area sources,
shared flow helpers and partition header are identical to WP-D6's
`f6cb2d8` reference. The fused D-infinity path also uses ties-to-even for
StreamNet's text and DBF decimal fields, matching the production C runtime.
[Image source lock](https://github.com/CLB-Engineering-Corporation/fim-commander/blob/main/containers/taudem/image-source-lock.json) ·
[Qualification PR #676](https://github.com/CLB-Engineering-Corporation/fim-commander/pull/676) ·
[Production PR #678](https://github.com/CLB-Engineering-Corporation/fim-commander/pull/678) ·
[TauDEM 5.5.0](https://github.com/dtarb/TauDEM/releases/tag/v5.5.0) ·
[Double-precision change](https://github.com/dtarb/TauDEM/commit/a6ba0f5e3e32d199cca07eb0e73a833b5ede5a3a)

On the same Spring Creek filled DEM, the archived WP-D6 runs quantify the
effect of replacing the installed 5.3.7 binaries with the newer arithmetic.
Bit differences count samples where both rasters are valid. Angle deltas
use the raw raster values in radians and include the wrap at 2π.

| Product | Float32 bit differences | Mask differences | Max absolute difference |
|---|---:|---:|---:|
| Angle | 1,407,826 | 0 | 6.28315544 rad |
| Slope | 5,997,207 | 0 | 4.76837158e-7 |
| Checked specific area | 5,077,062 | 1 | 12.79296875 m |
| Unchecked specific area | 5,107,831 | 0 | 20.0 m |

WP-D6's 5.3.7 unchecked AreaDinf replay on the same angles was bit-exact.
The full-chain difference therefore includes the effect of changed
upstream angles on fractions and on the propagation of the edge mask.

## Eight-rank legacy parity

The C++ programs were built on Windows from the production source pin
with GCC, MS-MPI and GDAL, using `-O2 -ffp-contract=off`. The checks reuse
the exact C++ native rasters and apply fim-commander's Python normalizer
with its pinned NumPy, pandas, GeoPandas, Rasterio and Arrow versions.
Both cases used 0.05 sq mi and parent and subject polygons.

| DEM | Native accumulation | Links / catchments | Harness |
|---|---|---:|---|
| Logan | Checked | 5,019 / 4,984 | All gates pass |
| Spring Creek | Unchecked | 1,276 / 1,276 | All gates pass |

All twelve native rasters matched bit for bit, including the nodata
masks. Tree, coordinates, SHP and SHX matched byte for byte. DBF matched
after the header date. All four COGs matched full-resolution and overview
sample bits and passed COG validation. Canonical geometry, attributes,
schemas, CRS and QA passed the existing vector gates.

## Tiled kernels

The facet pass computes slopes and initial angles with one-cell halos.
Tile-local breadth-first searches then converge fall and rise distances
across the perimeters. Each pass reduces the final distance maxima across
the raster before routing flats on the artificial surface. Later passes
take their seed elevations from the prior artificial surface.

AreaDinf counts outstanding local contributors and waits for finalized
external contributors. Only a ready perimeter cell causes a previously
visited tile to reload from cache or scratch. Every settled cell pulls
the contributors in TauDEM's east-through-southeast order, rounding to
Float32 after each weighted addition. This also handles cycles in the tile
dependency graph without transfer matrices or iterative approximations.
The same traversal propagates one edge flag and produces both area rasters.

## Tiled parity and performance

Rust implementation `7a4dda4` on Windows CLB-08, local NVMe, six requested
Rust workers and eight emulated ranks. These single measurements came from
a shared workstation. Peak RSS is the Windows peak working set.
Logan and Spring Creek include native
writes. ELC uses the eight published products and a 1 sq mi threshold.

| DEM | Mode or cap | Tile side | Seconds | Peak RSS (GiB) |
|---|---|---:|---:|---:|
| Logan | In memory | — | 4.315 | 0.079 |
| Logan | 2G | 64 | 11.474 | 0.072 |
| Logan | 2G | 100 | 7.377 | 0.071 |
| Logan | 2G, automatic | 512 | 4.126 | 0.120 |
| Spring Creek | In memory | — | 37.511 | 1.291 |
| Spring Creek | 2G | 512 | 25.296 | 0.875 |
| Spring Creek | 4G | 512 | 24.036 | 0.886 |
| Spring Creek | 8G | 512 | 23.993 | 0.883 |
| ELC | In memory | — | 478.277 | 23.495 |
| ELC | 2G | 1024 | 361.401 | 1.129 |
| ELC | 4G | 512 | 302.545 | 2.399 |
| ELC | 8G | 512 | 278.860 | 4.316 |

All tiled runs matched the in-memory SHA-256 hashes for all eight
published products. Logan and Spring Creek also matched the bytes of
the native network files and the samples and metadata of the native
rasters. ELC produced 235,483 stream cells, 99 links and 99 catchments.
The 2G ELC plan selected four workers.

## Reproduce

Run the legacy gates with the executables built from the image's pinned
TauDEM source and a fim-commander environment.

```powershell
python bench/delineate_e2e.py --rs $rs --cpp-dir $cpp --ranks 8 `
    --fim-delineate $fim --work $work --flow-direction-method dinfinity `
    case --dem $dem --stream-area-sqmi 0.05 --aoi
```

Spring Creek uses the same command with `--no-edge-check`. For the Rust
tile comparison, run with each listed cap and repeat using
`--mode in-memory`. Use `--tile-size 64`, `--tile-size 100` or the default
tile planner for Logan.

```powershell
$env:RAYON_NUM_THREADS = '6'
& $rs delineate -z $dem --out $out --stream-area-sqmi $threshold `
    --flow-direction-method dinfinity --mode tiled --max-memory $cap `
    --scratch-dir $scratch --receipt-json "$out/receipt.json" `
    --profile-json "$out/profile.json"
```

Compare the eight published products by SHA-256. For retained native
GeoTIFFs, compare sample bits, nodata masks and grid metadata because TIFF
block layout can vary with processing tile size.

## Dependencies

The lockfile stays at Terrio 0.10.0 from the CLB fork at `997b3a82`,
Rayon 1.12.0 and LZ4 Flex 0.14.2. Terrio 0.11.0 (2026-12-01) adds a faster
LZW decoder. The implementation uses the pinned fork's existing writer and
tile APIs. The official Rayon and LZ4 Flex tags are at the locked versions.
[Terrio 0.11.0](https://github.com/opengeos/terrio/releases/tag/v0.11.0) ·
[Terrio fork pin](https://github.com/CLB-Engineering-Corporation/terrio/commit/997b3a82) ·
[Rayon 1.12.0](https://github.com/rayon-rs/rayon/tree/v1.12.0) ·
[LZ4 Flex 0.14.2](https://github.com/PSeitz/lz4_flex/tree/0.14.2)
