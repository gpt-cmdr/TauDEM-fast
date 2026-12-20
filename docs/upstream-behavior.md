# TauDEM behaviors worth knowing

These are properties of the C++ TauDEM algorithms. taudem-fast reproduces the
ones in tools it ports, because C++ TauDEM is its specification. `src/` is kept
as the upstream reference, so fixes belong in
[dtarb/TauDEM](https://github.com/dtarb/TauDEM).

## D-infinity contributing area is not conserved

Applies to `dinfflowdir` followed by `areadinf`, in both engines.

### Straight paths along some neighbor directions lose area

D-infinity angles are Float32. The neighbor directions they are compared with
are Float64. Flow exactly along a neighbor direction can therefore pass on
slightly less than all of its area (the remainder is far below the `1e-5` share
cutoff and is dropped), and the Float32 accumulation then rounds down. It
depends on the direction:

| Flow towards | Area lost over 10,000 cells | over 100,000 | over 1,000,000 |
|---|---:|---:|---:|
| E, NE, NW, S | 0 | 0 | not measured for NE, NW; 0 for E, S |
| N | 0.037% | 0.39% | 3.7% |
| W | 0.055% | 0.51% | 5.2% |
| SW | 0.044% | 0.44% | not measured |
| SE | 0.099% | 0.94% | not measured |

The cases are planes with 1 m square cells, one straight path each, edge
checking off. So the same terrain rotated by 90 degrees gives a slightly
different answer. C++ TauDEM 5.3.7 (the 2016 Windows binaries) and taudem-fast
0.1.2 gave bit-identical results for every figure in the table. Diagonals
longer than 4,000 cells were run in chained segments. Method and full numbers:
[bench/results/dinf-conservation-2026-12.md](../bench/results/dinf-conservation-2026-12.md);
rerun with `bench/dinf_planes.py`.

Real terrain mixes directions, and the effect is much smaller there. On the
public TauDEM-Test-Data `Base/logan.tif` (30 m, 1.6 million cells), 8.2% of
cells flow exactly along N, W, SW or SE, and the largest basin's area is 0.0076%
below a Float64 accumulation of the same angles. Flat, ruled or hydro-enforced
surfaces with long straight runs are where it can matter.

### A share below 1e-5 is dropped, not redistributed

When an angle splits a cell's flow so that one neighbor's share is below
`1e-5`, that share is discarded and the other is not rescaled to 1 (`prop`,
`src/commonLib.cpp`). Along a path where every cell drops a share `e`, the area
after `n` cells is `(1 - (1 - e)^n) / e` instead of `n`. At `e = 0.9e-5` and
10,000 cells the kernel returns 9,563, or 4.4% low. This needs a flow angle within 0.0005 degrees of a
neighbor direction without being on it; `Base/logan.tif` has no share between
`1e-6` and `1e-5`.

`rust/tests/dinf_characterization.rs` fixes both behaviors. A change that moves
those values changes output relative to C++ TauDEM.

## AreaD8, AreaDinf and DinfDistDown give no message for cyclic directions

C++ `aread8` and `areadinf` process a cell once every cell draining to it is
done. Cells on a cycle of directions never are, so they stay nodata, and so
does everything downstream of a D-infinity cycle. The exit code is 0. With edge
checking on, this nodata looks like edge contamination. taudem-fast differs
on purpose: it stops with an error that gives the number of cells.

C++ `dinfdistdown` works the other way, from the stream up: it processes a
cell once every cell it drains to is done. Cells on a cycle of angles never
are, and neither is any cell that drains into one before reaching the stream,
so all of them stay nodata with exit code 0, indistinguishable from paths that
leave the grid or never meet the stream. taudem-fast stops with an error that
gives the number of those cells. In both, a cycle through a stream cell is not
a cycle, because a stream cell is done before the traversal starts.

## InunDepth gives no depth when the forecast equals a table flow

Applies to C++ `inundepth` (`src/InunDepth.cpp`, identical to upstream
`Develop` on 2026-12-08). `inundepth` is not ported to Rust.

The lookup takes the last row with `Q <= forecast` as the lower bound and the
first with `Q >= forecast` as the upper bound, and interpolates only when
`Q2 > Q1`. A row equal to the forecast is both bounds, so the catchment gets
depth `-9999` in the CSV and nodata in the map, with no message.

Table flows are held as Float32 and the forecast as Float64, so "equal" means
equal after that rounding:

| Forecast equals | Result |
|---|---|
| a flow Float32 holds exactly (0, 10, 20, 12.5), any row | no depth |
| the top row's flow, which Float32 rounds down (0.7) | no depth |
| an interior row's flow that Float32 cannot hold exactly (0.7, 12.3) | correct stage |
| the top row's flow, which Float32 rounds up (12.3) | correct stage |

Whole-number flows and a zero forecast are the likely ways to hit it. To check
a run, look for `-9999` in the depth CSV (`-depth`) for catchments whose forecast
is within their table's range. Run `python bench/inundepth_boundary.py` to
reproduce the table from the unmodified source; it needs only a C++ compiler.

A fix upstream would accept an exact match (`Q2 == Q1` gives `h1`) and compare
flows in one precision. Related: the same lookup assumes flows ascend with
stage within a catchment, which a HAND rating curve does not guarantee.
