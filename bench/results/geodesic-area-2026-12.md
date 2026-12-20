# Areas on a geographic CRS and `--geodesic-area`

2026-12-19, Windows 11, on top of `bcd9834`. C++ TauDEM is the 5.3.7 Windows
binaries, one process. All grids are synthetic.

## Error of the default areas and of `--geodesic-area`

EPSG:4326, 20 x 100 cells centred on 45 degrees N. The reference is the closed
form for the area between two parallels of the WGS84 ellipsoid.

| Case | Latitude span | Default | `--geodesic-area` |
|---|---:|---:|---:|
| `areadinf`, flow to the south, last row | 1 degree | 0.7157 x | 1 |
| `areadinf`, flow to the south, last row | 10 degrees | 0.7692 x | 1 |
| `areadinf`, flow to the east, last row | 1 degree | 1.0002 x | 1 |
| `areadinf`, flow to the east, last row | 10 degrees | 1.0015 x | 1 |
| `streamnet`, largest error of any stream cell | 1 degree | 0.89% | 5.8e-8 |
| `streamnet`, largest error of any stream cell | 10 degrees | 10.0% | 1.9e-7 |

`areadinf` ratios are default over true. The true samples are within 2e-6 of
the reference in every row, which the test checks with the width across the
flow. They differ from 0.709 because the last row is at 44.5 and 40 degrees and
the rows above it have other widths.

With D-infinity flow split between neighbors, the Float64 areas leaving the
grid add up to the sum of all cell areas within 1e-12.

Rerun with `cargo test --release --test geodesic_area -- --nocapture`; the
conservation check is `true_areas_are_conserved`.

## Default output is unchanged

Four DEMs of 260 x 300 cells with noise and a nodata corner: EPSG:4326 over 1
and 10 degrees, EPSG:32615 with 10 x 10 m and with 10 x 14 m cells.

| Comparison | Result |
|---|---|
| Files of `bcd9834` and this change: all seven tools; `areadinf` in memory and tiled, with and without `-nc`, and with `-wg` | Byte-identical |
| `areadinf` against C++ on the same angles: checked, `-nc`, `-nc -wg`; in memory and tiled | Bit-exact in all 12 cases (4 DEMs x 3 option sets), each in both modes |
| `streamnet` against C++: `ord`, `w`, `tree.dat`, `coord.dat` | Identical |
| `streamnet --geodesic-area` against the default | Only areas differ; nothing differs on EPSG:32615 |

Angles from `dinfflowdir` differ from 5.3.7 in some cells before and after this
change: the port follows 5.5.0, which computes the facets in double precision.
