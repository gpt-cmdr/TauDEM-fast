# DinfDistDown (HAND) parity

The C++ reference is upstream TauDEM v5.5.0 (`5616ab39`, which contains the
double-precision VSLOPE change from `a6ba0f5`). It was built from source with
`make release COMPILER=linux` (GCC 11, Open MPI 4.1.2, GDAL 3.4.1) in an
Ubuntu 22.04 `linux/amd64` container. taudem-fast was this branch, built as a
static `x86_64-unknown-linux-musl` binary and run in the same container on a
2 vCPU Intel Xeon VM. For each DEM, `ang`, `fel` and `src` came from one
one-rank C++ run of PitRemove, DinfFlowDir, AreaD8 and Threshold, and both
engines read those same files.

Comparisons checked Float32 sample bits (so signed zeros and NaN payloads
count), the nodata masks, data type and dimensions. They used an independent
comparer, not `bench/parity.py`.

## Matrix

For each DEM: four distances (`h`, `v`, `p`, `s`) × three statistics (`ave`,
`max`, `min`) × {edge check, `-nc`} × {no weights, `-wg`}. `-wg` was skipped
for `v`, where C++ ignores it. Each combination was compared against C++ at
`mpiexec -n 1` and `-n 4`, giving 84 comparisons per DEM. The weight rasters
were 1 + D-infinity slope (clipped to 0..5), with a 40 × 40 nodata block so
that weight-nodata contamination is exercised.

| Dataset | Grid | Threshold | Comparisons | Result |
|---|---|---|---|---|
| Base / Logan (`Input/Base/logan.tif`) | 985 × 1,660, 30 m | 200 | 84 | 84 bit-identical, 0 mask differences |
| USGS 3DEP 1 m `USGS_1M_14_x65y520_ND_3DEPProcessing_D22`, window xoff 4500, yoff 6500 (Red River Valley, ND; public domain) | 2,500 × 2,500, 1 m, EPSG:26914; 3,229,438 cells (51.7%) routed across flats by D8 | 1000 | 84 | 84 bit-identical, 0 mask differences |

A third case checks non-finite angles. 300 cells of the Logan `ang.tif`
were set to NaN (150 on the stream, 150 off it; random seed 7), with the
same `fel` and `src`. Its matrix has no `-wg` (24 combinations at 1 and 4
ranks, 48 comparisons), and all 48 are bit-identical. TauDEM's `isNodata`
treats NaN as data, so a NaN stream cell is 0 and a NaN cell off the stream
has no receivers. The first version of this port treated NaN angles as
nodata and differed from C++ in 25,835 cells of the `-m ave v -nc` result;
it was fixed after review.

On the flat window, `-m ave v` (HAND) has 5,595,842 valid cells with a median
of 0.011 m, and 96.7% of cells lie within 1 m of their drainage.

## Memory

The command runs in memory only. It estimates its working set as 48 MiB
plus 4 bytes per input grid per cell (`ang`, `src`, and `fel` and `-wg`
where used), 2 bytes for the receiver masks and pending counts, 4 bytes per
result grid (two for `p`) and 4 bytes for a ready queue that can hold every
cell: 18 to 30 bytes per cell. It refuses a raster whose estimate exceeds
`--max-memory` (default as for the other commands).

## Precision details reproduced

- `distr + p * term` and `sump + p` are evaluated in double and stored as
  float; `term` is float arithmetic. The final average is a float division.
- `dist[j][k]` is computed in double from the row's cell size and stored as
  float.
- The horizontal maximum starts from 0. Every other maximum, and every
  minimum, starts from the first receiver that has a result.
- A weight nodata sets the contamination flag but still adds with weight 1.
- `p` takes `sqrt(h*h + v*v)` in float after the traversal. A cell is
  nodata where the vertical result is nodata.
- A cell with no receiver that has a result is nodata even under `-nc`.

A cell's value depends only on the final values of its receivers, so the
result does not depend on the visiting order. That is why C++ gives the same
answer at 1 and 4 ranks on these projected grids.

## Timing

These are single wall-clock measurements on the 2 vCPU VM, including process
launch and raster I/O, on the 6.25 M-cell window with `-m ave v` and the edge
check.

| Engine | Time |
|---|---:|
| C++ 5.5.0, 1 rank | 6.2 s |
| C++ 5.5.0, 4 ranks (oversubscribed) | 6.3 s |
| taudem-fast (single-threaded traversal) | 2.6 s |

The traversal is sequential in this version. Parallelising it, and
benchmarking on larger DEMs and more cores, are left for a follow-up.

## Not covered

Geographic grids (see the `getdxdyc` halo-row note in `wp-d6-dinfinity.md`,
which also applies to this tool's dependency counts under C++ MPI), DEMs with
interior nodata holes, grids above 6.25 M cells, Windows, and tiled mode.
