# Where the speed comes from, and why the output does not change

taudem-fast produces the same rasters as C++ TauDEM: on the real-LiDAR terrains in
[`bench/results/clb-t3-real-lidar-2026-11.md`](../bench/results/clb-t3-real-lidar-2026-11.md)
every cell of `fel`, `p`, `sd8` and `ad8` matches, at 1, 4 and 6 MPI ranks. On the same
terrains it is 100 to 1,000 times faster. Nothing in the speedup comes from an
approximation, a "fast mode" or a different hydrologic rule. Each stage either

- computes a result that has only one correct answer, so a faster algorithm must give the
  same numbers, or
- keeps TauDEM's exact rule and only changes the *schedule* in which the work is done.

Where floating-point order matters, the Rust code adds numbers in TauDEM's order.

## 1. Flat routing in D8FlowDir: almost all of the C++ time

On real LiDAR terrains, C++ TauDEM spends almost all of its time in one place: routing
flow across flat areas after the depressions are filled. On Muncie (36 M cells, 73% flat
after filling), D8FlowDir took 1,945 s at 4 ranks, and 1,943 s of that was flat
resolution. PitRemove and AreaD8 took about 3 s each.

TauDEM routes flats with Garbrecht and Martz (1997). It builds two integer "increment"
fields over each flat: one that grows away from where the flat drains (toward lower
ground) and one that grows away from higher ground. Flow then follows the combined
surface. The C++ code (`d8.cpp`, `resolveflats`) builds each field like this:

```text
repeat
    for every flat cell in the raster
        if the cell is not yet next to a cell that has stopped
            add 1 to its increment
    exchange partition borders between MPI ranks and sum the count of changes
until no cell changed
```

A cell keeps growing until a neighbour stops, so the loop runs once for every step of
the longest drainage path across the widest flat. Every pass rescans *every* flat cell
in the raster, including the ones that stopped long ago. The cost is

> (number of flat cells) × (longest flat drainage distance)

On Muncie that is 25.9 M flat cells × about 2,600 passes, about 68 billion cell visits,
each checking eight neighbours. Each pass also waits for an MPI border exchange and a
global sum. That is why Muncie takes half an hour and Lake Maurepas (181 M flat cells)
did not finish in 3 hours.

**The observation that removes that cost:** after the loop ends, each cell's increment
is the number of passes before a neighbour stopped. That is exactly the cell's
breadth-first distance from the cells that stop first. So the whole field is a distance
field, and a breadth-first search computes it by visiting each flat cell once:

```text
level 1 = the cells that stop first (TauDEM's own test)
for level = 2, 3, ...
    the next frontier = unassigned flat neighbours of the current frontier
    give each of them this level
```

taudem-fast's `rust/src/d8.rs` does this. It runs the search one level at a time, with
each frontier spread across threads. A cell's level is its distance, so it does not
depend on which thread reaches it first; the field, and every direction derived from
it, is identical to TauDEM's. The stopping test, the neighbour order, the diagonal
"don't cross" rule and TauDEM's repeat-until-no-change outer loop are all kept.

The cost drops from (flat cells × distance) to (flat cells). On Muncie, all three flat
passes take 0.69 s on 8 threads, compared with 1,943 s for C++ at 4 ranks.

One case does differ, on purpose: C++ stores the increments as 16-bit integers, which
overflow on a flat more than 32,767 cells across, and then produce wrong directions.
taudem-fast stores them in 16 bits and repeats the pass with 32 bits if one would
overflow. Where C++ does not overflow, which includes every terrain we have tested, the
results are the same.

## 2. PitRemove

C++ TauDEM fills depressions with Planchon and Darboux (2001): it raises every cell to a
high value and repeatedly sweeps the raster, lowering cells, with an MPI border exchange
after each sweep, until nothing changes.

taudem-fast uses Priority-Flood (Barnes, Lehman and Mulla, 2014), which grows inward from
the outlets in elevation order and touches each cell once. Large rasters are split into
tiles that are flooded in parallel and joined through a small graph of spill points
between tiles (Barnes, 2016).

The two algorithms answer the same question: each cell's filled elevation is the lowest
level at which water could leave it, the minimum over all paths to an outlet of the
highest cell on the path. That number is unique, so any correct algorithm produces it.
The one detail that is not unique is the sign of a filled zero (−0.0 and 0.0 compare
equal); taudem-fast restores the sign the C++ code writes (`rust/src/flood.rs`,
`fix_zero_signs`).

## 3. AreaD8

C++ AreaD8 walks a queue of cells whose upstream neighbours are done, and passes partial
sums between MPI ranks until every rank is finished.

taudem-fast counts each cell's upstream neighbours, then processes cells in parallel as
soon as all their upstream neighbours are final. Float32 addition is not associative,
so each cell adds its upstream areas in TauDEM's fixed neighbour order. Every cell
therefore gets the same float32 value, including above 2^24 cells, where float32 can no
longer count exactly (`rust/src/area.rs`).

## 4. Steepest-descent directions

Directions on sloping cells are independent per cell, so they run in parallel. TauDEM's
"don't cross" rule depends on directions already assigned in row-major order, which is
inherently sequential. taudem-fast finds the rare cells where a diagonal would cross in
parallel, then revisits only those cells, in TauDEM's order. On Muncie no cell needed a
fix.

## 5. Everything around the algorithms

- **One process, no MPI.** C++ TauDEM runs each tool as a separate set of MPI processes
  that read the input file, exchange partition borders on every iteration and write a
  file. taudem-fast runs threads in one process. `pipeline` reads the DEM once and keeps
  the filled DEM and directions in memory between stages.
- **Smaller working data.** Directions are 1 byte per cell, not 2; flat increments pack
  two fields in one word. The chain needs about 9 bytes per cell, against 24 to 40 for
  C++ (summed across ranks), so 1-billion-cell terrains fit in memory on a workstation,
  and larger ones run tiled within a memory cap.
- **Fast I/O.** GeoTIFF strips and tiles are decompressed and compressed in parallel, with
  a SIMD DEFLATE implementation.

## Compared with WhiteboxTools

WhiteboxTools is also written in Rust, so the language alone does not explain the
speed. On the same workstation taudem-fast ran the fill → D8 → accumulation chain
3.6 to 10.5 times faster than WhiteboxTools. Most of the gap is depression filling:
on Lake Maurepas, WhiteboxTools' `FillDepressions --fix_flats` took 333 s, where
taudem-fast's tile-parallel Priority-Flood took 5.2 s and all of its flat routing
12.2 s. WhiteboxTools also answers differently: it fills at the raster edge where
TauDEM drains, routes flats another way, and its flat gradient raised parts of Lake
Maurepas by up to 9.6 ft. Details, including how far its streams sit from TauDEM's,
are in [`bench/results/whitebox-2026-12.md`](../bench/results/whitebox-2026-12.md).

## How the "same output" claim is checked

- `bench/parity.py compare` checks every cell of every raster against C++ TauDEM output.
  The real-LiDAR results are in `bench/results/clb-t3-real-lidar-2026-11.md`.
- StreamNet's shapefile, tree and coordinate files are compared field by field
  (`bench/streamnet_compare.py`), including link numbering under `--emulate-ranks N` to
  match a given MPI rank count.
- The TauDEM test-data cases are run through the same harness (`bench/README.md`), and the
  Rust test suite runs in CI on every change.
- The `taudem-fast-validation` agent skill describes how to repeat these checks on any
  terrain, and which differences are accepted (file bytes, CRS text, DBF date stamps).
