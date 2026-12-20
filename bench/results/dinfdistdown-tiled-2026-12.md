# Tiled DinfDistDown (HAND): parity, memory and speed

`dinfdistdown` now runs tiled (`--mode tiled`, and `--mode auto` when the
in-memory estimate exceeds `--max-memory`). This report gives the evidence
that tiled output is bit-identical to in-memory output, that the peak working
set stays within the budget, and what the tiling costs in time. Runs made on
20 December 2026 on one Windows 11 machine (Intel i9-11900KF, 8 cores, 64 GB
RAM). Other jobs shared the CPU during some runs, so each timing below is the
fastest of 2 or 3 interleaved runs.

## The change

A cell's distance depends only on the final values of the cells it drains to
(its receivers). The per-cell computation is one function
(`distdown::evaluate_cell`), shared by the in-memory drivers and the tiled
driver (`distdown_tiled`):

- Inputs (angles, stream flags, elevations, weights), per-cell states,
  receiver masks and results are tile layers in a `TileCache`, which keeps
  tiles uncompressed while it has room, then compresses or spills them to
  `--scratch-dir`. Only the tile perimeters (published results, elevations,
  weights, waiting masks: 21 bytes per perimeter cell) are held outside it.
- A tile settles every cell whose receivers are final, publishes the results
  of its perimeter cells, and queues its neighbors. A queued tile is loaded
  only when one of its waiting perimeter cells now has every receiver final.
  Tiles run on a work queue without rounds or barriers; a tile that is
  running when a neighbor publishes runs again.
- Interior cells keep their count of receivers not final yet between visits;
  on a revisit only the perimeter cells are recounted.

Each cell is computed once, from the same final receiver values, by the same
function, so the result does not depend on tile size, visiting order or
thread count. Cells left unsettled lie on a cycle or drain into one; they are
counted over all tiles and the first in row-major order is reported, as
`FlowCycle::DinfDistDown` in memory.

## Tests

- `tests/distdown_tiled.rs`: all 12 `-m` combinations × {edge check, `-nc`} ×
  {no weights, `-wg`}, against `try_dinf_dist_down`, compared with
  `f32::to_bits`, at 1 and 4 threads, on:
  - D-infinity angles of a filled random DEM (150 × 110) with streams on
    whole rows and columns (on tile borders), nodata, NaN and negative
    angles, NaN stream samples, elevation and weight nodata; tiles 7, 16, 64,
    512 and 1 × 110 strips;
  - the same on 120 × 90 with a different spacing on every row; tiles 16 × 7,
    150 × 1 and 33 × 64;
  - a serpentine path crossing every tile many times with split flow (70 ×
    40); tiles 7, 16, 64 and 1 × 1;
  - random split southward flow with flats (97 × 61); tiles 7, 16, 64, 512,
    97 × 1;
  - spilling: a 64 KiB cache on 300 × 200 cells, 32-cell tiles.
  0 differing bits in every case.
- Cycles: 200 random grids up to 24 × 24 with angles on multiples of pi/8
  (cycles within and across tiles, basins draining into them, cycles broken
  by stream cells) on tiles 1 × 1, 2 × 3, 4 × 4 and 5 × 2; and a 2 × 2 cycle
  across the corner of four tiles with every other cell draining into it,
  then broken by a stream cell. The tiled error equals the in-memory error
  (cell count and first cell) in every case.
- `tests/flow_cycles_cli.rs`: the CLI in memory, `--mode tiled --tile-size
  17` and `--mode auto --max-memory 40M --tile-size 16` (which reports `Mode:
  tiled`) give bit-identical files for 7 methods × {`-nc`, `-wg`}; a cyclic
  input fails with the same message in each mode and leaves no output file;
  `--mode in-memory` over the budget is refused.

## Synthetic DEMs

`bench/make_dem.py --size 1e7` (4,000 × 2,500) and `--size 1e8` (12,500 ×
8,000), seed 42: pits, broad flats, nodata holes and a ragged nodata edge.
Inputs from taudem-fast: `pipeline -z dem -fel fel -src src -thresh 2000`
(1e7) or `-thresh 5000` (1e8), then `dinfflowdir -fel fel -ang ang -slp slp`.
The slope raster served as `-wg`. Peak working set was sampled every 20 ms;
`process_peak_rss_bytes` from `--profile-json` agrees to within 1 MiB.

## 100,000,000 cells, `-m ave v` (HAND), 8 threads

| Run | Wall s | Peak working set | vs in-memory | Tile loads |
|---|---:|---:|---:|---:|
| `--mode in-memory` | 3.56 | 2,189 MiB | 1.00 | |
| `--mode tiled` (default budget) | 4.98 | 1,546 MiB | 1.40 | 1,792 |
| `--mode tiled --max-memory 1G` | 6.97 | 639 MiB | 1.96 | 1,775 |
| `--max-memory 512M` (auto: tiled) | 7.23 | 327 MiB | 2.03 | 1,757 |

512-cell tiles (400 tiles), 63,886,568 cells with a value. All tiled outputs:
0 differing bits from the in-memory output.

At 1 thread: in memory 14.85 s, tiled under `--max-memory 1G` 28.10 s (1.89),
578 MiB, 0 differing bits.

An extreme budget: `-m max p -wg` (the most layers) under `--max-memory 256M`
(in memory needs 2,952 MiB): peak 158 MiB, 26.95 s against 4.48 s in memory;
the planner gives 2 workers, and 590 MiB of tiles spill. 0 differing bits.

## 10,000,000 cells, 8 threads

| `-m` | In memory | Tiled (default budget) | Ratio | Differing bits (8 threads; 1 thread, 777-cell tiles) |
|---|---:|---:|---:|---|
| `ave v` | 0.48 s, 163 MiB | 0.63 s, 178 MiB | 1.31 | 0; 0 |
| `ave h` | 0.40 s, 211 MiB | 0.51 s, 125 MiB | 1.27 | 0; 0 |
| `max p -wg` | 0.57 s, 326 MiB | 0.81 s, 308 MiB | 1.42 | 0; 0 |
| `min s -nc` | 0.46 s, 250 MiB | 0.59 s, 177 MiB | 1.28 | 0; 0 |
| `max h -nc -wg` | 0.47 s, 173 MiB | 0.67 s, 168 MiB | 1.43 | 0; 0 |

With the default budget the cache keeps every tile in RAM, so a tiled run of
a raster that fits in memory need not use less memory than the in-memory run.

## Limits

- No parity run against C++ TauDEM was needed: the in-memory output, which
  matches C++ TauDEM 5.5.0 (`dinfdistdown-hand-2026-12.md`), is unchanged
  (its kernel moved into `evaluate_cell` without a change of arithmetic; the
  existing sequential-versus-parallel tests pass), and tiled output equals it
  bit for bit.
- A flow path that crosses many tile boundaries makes its tiles load again;
  on the 1e8 DEM each tile loaded 4.4 times on average.
