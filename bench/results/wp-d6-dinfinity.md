# WP-D6 D-infinity parity

CLB-08 on Windows with four Rust threads or C++ MS-MPI ranks unless specified.
The C++ reference was built from `f6cb2d8` (TauDEM 5.6.0-beta, including
double-precision VSLOPE from `a6ba0f5`) using GCC, GDAL 3.12.1 and
`-O2 -ffp-contract=off`. Comparisons checked Float32 sample bits,
including the nodata payloads, and GeoTIFF nodata masks.

| Dataset | Products | Rust comparison |
|---|---|---|
| Base / Logan, filled and unfilled | Angles, slopes, checked area | Exact against TauDEM-Test-Data |
| Base / Logan weighted, Topo3 and double weights | Checked area | Exact against TauDEM-Test-Data |
| Base / Logan dual | Checked and unchecked area | Exact against TauDEM-Test-Data checked and fresh C++ `-nc` |
| fts | Angles and slopes | Exact against TauDEM-Test-Data |
| Geographic / Eno | Angles and slopes | Exact against TauDEM-Test-Data |
| Geographic / Eno | Checked area | Exact against fresh one-rank C++. Against the archived twelve-rank fixture, 31,863 value differences and zero mask differences |
| sinmapsi | Angles, slopes and checked area | Exact against TauDEM-Test-Data |
| gridtypes | Angles and slopes | Exact against TauDEM-Test-Data after lossless BIL-to-GeoTIFF input conversion |
| DinfConcLimAccum input replay | Checked area | Exact against TauDEM-Test-Data |
| AreaDinf outlet cases (Base, Geographic and AreaDinf) | Outlet-restricted checked area | Rust returns an explicit unsupported-option error |
| Spring Creek | Angles, slopes, checked and unchecked area | Exact against fresh four-rank C++ for all four rasters. Fused Rust also matches standalone, including fill |

The archived Eno result matches a fresh twelve-rank C++ run. In
`linearpart.h`, `getdxdyc` updates its output arguments only for rows
owned by the current rank. AreaDinf therefore reuses the preceding
spacing for a contributing neighbor in a halo row. Rust uses each
contributor's row spacing and produces the same result at any thread count.

The installed TauDEM 5.3.7 binary predates the double-precision VSLOPE
change. Its Spring Creek angles and slopes differed from Rust in
1,407,826 and 5,997,207 values respectively, with identical masks.
Its unchecked AreaDinf matched Rust exactly with the Rust angles as
the common input.

## Spring Creek timing

The 10,323 × 5,380 terrain contains 55,537,740 cells. On the common
filled grid, C++ identified 4,023,381 initial flats. These are single
wall-clock measurements on a shared machine, including process launch
and raster I/O.

| Operation | C++ 5.6.0-beta | Rust |
|---|---:|---:|
| DinfFlowDir | 550.30 s | 5.84 s |
| AreaDinf checked | 31.53 s | 4.87 s |
| AreaDinf unchecked | 31.59 s | 8.09 s |
| Both AreaDinf rasters | 63.12 s (two invocations) | 7.62 s (dual) |
| Fused PitRemove, DinfFlowDir and dual AreaDinf | — | 15.70 s |

## Tiled follow-up

DinfFlowDir needs global fall and rise distances across tile boundaries,
including float-angle crossing checks, the global last-rise level and the
artificial surface on subsequent passes. AreaDinf needs both fractional
receivers and each source row's geometry in its tile boundary exchange.
The tile graph must preserve the order of contributing neighbors and the
Float32 rounding after each addition. This applies to fractional sums at
all magnitudes. The same graph can propagate a contamination bit along
both receivers for dual output.
