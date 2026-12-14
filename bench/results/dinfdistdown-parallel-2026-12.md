# Parallel DinfDistDown (HAND): parity and thread scaling

`dinfdistdown` now evaluates cells on the rayon pool. This report gives the
evidence that the output is unchanged, bit for bit, at every thread count, and
how the run time scales, against C++ TauDEM 5.5.0 (`5616ab39`) at several MPI
rank counts. All runs were made between 11 and 12 December 2026.

![HAND compute time on a 100,240,144-cell DEM, two machines](../../docs/assets/dinfdistdown-parallel-scaling.png)

## The change

Every cell's value depends only on the final values of the cells it drains
to (its receivers), so cells can be computed in any order that respects that
dependency. The per-cell computation, with TauDEM's precision rules, is one
function (`Kernel::evaluate`) shared by two drivers:

- `dinf_dist_down` (used by the command): stream cells and cells without
  active receivers are handed to the rayon pool in batches of 1,024. Each
  task works through its own stack: it evaluates a cell, stores the result,
  and decrements the pending count of every cell that drains into it (an
  atomic compare-and-swap, `AcqRel`). The receiver that brings a count to
  zero pushes that cell onto its own stack. A stack that reaches 2,048 cells
  hands its top 1,024 to a new task, which idle threads steal. There is no
  global step or barrier.
- `dinf_dist_down_sequential`: the merged single-queue driver, kept as the
  reference.

Because each cell is computed exactly once, from final receiver values, by
the same function, the result does not depend on the order or the thread
count. Floating-point operations per cell are the same as in the sequential
driver; no sums are split across threads.

An earlier version of this change processed the cells in wavefronts with a
barrier after each one. On the flat 1 m window below, 1,598 of its 1,835
wavefronts had fewer than 2,048 cells, and it stopped scaling after 8 threads
(the "v1" lines in the tables). The barrier-free driver replaced it.

## Unit tests

`parallel_matches_sequential_bit_for_bit` (97 × 61 random terrain: split
flow, flats, 3% nodata and 1% NaN angles, stream and NaN stream samples,
elevation and weight nodata) runs all 4 distances × 3 statistics × edge check
× weights at 1, 2, 3, 8 and 16 threads and compares every cell's bits with the
sequential driver. A second test on a 3,000 × 12 grid makes stacks split and
tasks hand work over, at 2, 8 and 16 threads. The `distdown` tests and
`cargo clippy --all-targets --locked -- -D warnings` pass with Rust 1.99.1 on
x86_64 and aarch64 (Linux in Docker on Windows and macOS), and
`cargo fmt --check` and the full `cargo test --release --locked` pass on
x86_64 Linux.

## Parity against C++ TauDEM 5.5.0

C++ TauDEM was built from upstream source (`make release COMPILER=linux`).
For each DEM, `fel`, `ang` and `src` came from C++ PitRemove, D8FlowDir,
AreaD8, Threshold and DinfFlowDir; both engines read the same files. The
comparer reads both rasters with GDAL and requires identical raw bits in every
cell, including cells that are nodata in both (so the stored nodata value must
match), and identical nodata value, mask flags, data type and geotransform,
and the same CRS (GDAL `IsSame`). A missing or unreadable output counts as a failure.

Full matrix: 4 distances × 3 statistics × {edge check, `-nc`} × {no weights,
`-wg`} (`-wg` skipped for `v`), C++ at 1 and 4 MPI ranks against taudem-fast
at 1, 2 and 8 threads (252 comparisons). Weights are 1 + D-infinity slope
clipped to 0..5, with a 40 × 40 nodata block at (rows / 3, cols / 3). The NaN
variant sets 300 angles to NaN (150 on the stream, 150 off it, numpy
`default_rng(7)`) and runs without `-wg` (144 comparisons).

| DEM (public domain) | Grid | Comparisons | Bit-identical |
|---|---|---:|---:|
| Logan (`Input/Base/logan.tif`), threshold 200 | 985 × 1,660, 30 m | 252 + 144 NaN | 396 |
| USGS 3DEP 1 m `USGS_1M_14_x65y520_ND_3DEPProcessing_D22`, window xoff 4500, yoff 6500 (Red River Valley, ND; very flat) | 2,500 × 2,500, EPSG:26914 | 252 | 252 |
| USGS 3DEP 1 m `USGS_1M_13_x44y439_CO_ArapahoRooseveltPikeNF_D23`, window xoff 7000, yoff 4500 (Mount Evans area, CO; relief 866 m) | 2,500 × 2,500, EPSG:26913 | 252 + 144 NaN | 396 |
| USGS 1/3 arc-second `USGS_13_n40w106`, window xoff 3800, yoff 2800 (Front Range, CO; relief 2,284 m) | 3,000 × 3,000, NAD83 geographic | 252 + 144 NaN | 396 |
| Same 1 m CO tile, window xoff 2250, yoff 4250, crossing the lidar project boundary (2,157,501 nodata cells), plus 76,591 cells of punched interior holes (40 rectangles of 1-60 cells, a disk of radius 120 cells, 0.1% single cells; `default_rng(11)`) | 2,500 × 2,500, EPSG:26913 | 252 + 144 NaN | 396 |
| `USGS_13_n40w106`, whole tile | 10,812 × 10,812 = 116,899,344 cells, NAD83 geographic | 16 | 16 |
| `USGS_13_n40w107` + `USGS_13_n40w106` joined with `gdalbuildvrt` | 21,612 × 10,812 = 233,668,944 cells, NAD83 geographic | 17 | 17 |
| Total | | 1,869 | 1,869 |

Thresholds were 1000 cells except for Logan. On the two whole tiles four
methods cover all distances, statistics, `-nc` and `-wg`: `ave v`,
`ave h -nc`, `max p -wg`, `min s -nc -wg`. On the 116.9 M-cell tile, C++ at 1
and 2 ranks was compared with taudem-fast at 1 and 2 threads (2 vCPU host). On
the 233.7 M-cell DEM, `ave v` was compared at C++ 8, 16 and 24 ranks and
taudem-fast 1, 8, 16, 24 and 32 threads, and each other method at C++ 24
ranks and taudem-fast 1 and 32 threads, all against C++ at 1 rank.

The matrices and the 116.9 M-cell tile ran on a 2 vCPU Linux VM (Ubuntu
24.04, GCC 13, Open MPI 4.1.6, GDAL 3.8.4); the 233.7 M-cell DEM on the Acer
below.

On the 116.9 M-cell tile, `max p -wg` was first refused at the default
memory budget of that 7.6 GB VM ("needs an estimated 4730 MiB in memory, above
the 3884 MiB budget"); with `--max-memory 6G` it ran with a peak of 3.54 GB
and matched.

## Thread scaling

`dinfdistdown -m ave v` (HAND) on the whole Red River tile
(`USGS_1M_14_x65y520_ND_3DEPProcessing_D22`, 10,012 × 10,012 =
100,240,144 cells, all valid, 58.8 M cells on flats; 97,681,797 valid HAND
cells). Inputs were made once with taudem-fast (threshold 1000) and stored as
GTiff, LZW, one-row strips, as C++ writes them; taudem-fast's own `fel`, `ang`
and `src` came out byte-identical on both machines. C++ times are the Read, Compute and Write
times it prints; taudem-fast times are the `read`, `dinfdistdown` and `write`
spans of `--profile-json`. Medians of 3 interleaved rounds, in seconds. Every
output at every rank and thread count was bit-identical to C++ at 1 rank.

Both machines ran Docker Desktop (Linux VM; Ubuntu 22.04 image, GCC 11,
Open MPI 4.1.2, GDAL 3.4.1, Rust 1.99.1):

- MacBook Pro, Apple M3 Max (12 performance + 4 efficiency cores), 64 GB,
  macOS; VM with 16 CPUs and 7.65 GiB.
- Acer Predator PH16-71, Intel Core i9-13900HX (8 performance + 16
  efficiency cores, 32 threads), 32 GB, Windows 11, WSL 2; VM with 32 CPUs
  and about 15 GB.

### Compute

| Workers | C++ (M3 Max) | taudem-fast (M3 Max) | C++ (i9) | taudem-fast (i9) |
|---:|---:|---:|---:|---:|
| 1 | 50.66 | 5.18 | 57.43 | 7.98 |
| 2 | 26.38 | 2.85 | 31.61 | 4.36 |
| 4 | 13.39 | 1.46 | 17.13 | 2.31 |
| 8 | 6.85 | 0.80 | 10.94 | 1.45 |
| 12 | | 0.57 | | 1.32 |
| 16 | 4.51 | 0.53 | 8.19 | 1.13 |
| 24 | | | 6.83 | 0.88 |
| 32 | | | 7.26 | 0.78 |

taudem-fast's compute speed-up from 1 thread is 9.8× at 16 threads on the M3
Max and 10.2× at 32 threads on the i9. Best against best, it computes 8.5×
(M3 Max) and 8.8× (i9) faster than C++.

### Whole run (read + compute + write)

| | M3 Max | i9-13900HX |
|---|---:|---:|
| C++, 1 rank | 57.85 | 65.32 |
| C++, best | 8.17 (16 ranks) | 10.61 (24 ranks) |
| taudem-fast, 1 thread | 8.19 | 11.60 |
| taudem-fast, best | 1.29 (16 threads) | 1.82 (32 threads) |

At the highest thread counts reading (0.52 s and 0.67 s) and writing (0.24 s
and 0.34 s) are now more than half of taudem-fast's total.

The earlier wavefront driver ("v1"), for comparison: compute 8.73 s (1
thread), 1.69 s at best (12 threads) and 2.21 s at 16 threads on the M3 Max;
14.58 s, 3.38 s at best (8 threads) and 4.71 s at 32 threads on the i9.

### Larger DEM (233.7 M cells, i9-13900HX)

The joined `n40w107` + `n40w106` DEM above (steep terrain, geographic
coordinates; inputs with C++ at 16 ranks in 266 s; 226,323,578 valid HAND
cells). HAND, medians of 3, compute / total in seconds:

| Workers | C++ | taudem-fast |
|---:|---:|---:|
| 1 | 133.10 / 153.35 | 16.89 / 29.95 |
| 8 | 21.72 / 29.96 | 2.98 / 6.13 |
| 16 | 16.43 / 25.48 | 2.10 / 4.77 |
| 24 | 13.91 / 22.94 | 1.80 / 4.25 |
| 32 | | 1.62 / 3.88 |

Other methods, one run, compute in seconds, C++ at 24 ranks against
taudem-fast at 32 threads: `ave h -nc` 12.23 / 1.43, `max p -wg` 14.62 /
1.80, `min s -nc -wg` 13.86 / 1.65.

### Against the previous driver, on plain x86

The parallel driver against the single-queue driver it replaces (kept as
`dinf_dist_down_sequential`), on ordinary x86 hardware: the 2 vCPU Intel Xeon
VM above, whole `USGS_13_n40w106` tile (116,899,344 cells), `-m ave v`, inputs
from C++. Both drivers were run from one build that could select either
driver (otherwise identical to this branch); times are the `dinfdistdown`
span of `--profile-json`, two runs each, in seconds:

| Threads | Previous driver | Parallel driver |
|---:|---:|---:|
| 1 | 26.74 / 26.63 | 10.43 / 10.57 |
| 2 | 23.75 / 24.68 | 4.99 / 4.94 |

The parallel driver is about 2.5 times faster on one thread and about 5 times
on two. The one-thread gain was not analysed; a likely factor is that each
task works depth-first from its own stack instead of draining one
first-in-first-out queue, which keeps neighbouring cells in cache. The i9-13900HX
above is also ordinary x86 (DDR5, no unified memory).

## Memory

The estimate (`bytes_per_cell`) now counts the input grids (4 bytes each),
the receiver masks and pending counts (1 byte each), the atomic result grids
and their converted copies (8 bytes per result grid) and the list of starting
cells with its per-task copies (up to 8 bytes): 26 to 42 bytes per cell, plus
48 MiB, against 18 to 30 before. Measured peaks (GNU time, max RSS) stay
below it and do not grow with the thread count: 2.21-2.24 GB for HAND on the
100.2 M-cell tile at 1 to 32 threads (about 23 bytes per cell), 5.1 GB on
233.7 M cells, and 6.9 GB for `max p -wg` there (estimate 42 bytes per cell,
9.1 GiB).

## Limits

- Three rounds per setting on two laptops, each inside a Docker VM; one
  thread-scaling DEM, plus the 233.7 M-cell DEM on one machine.
- No native Windows or macOS build was timed.
- The memory estimate is conservative; it was not tuned to the measured
  peaks.
