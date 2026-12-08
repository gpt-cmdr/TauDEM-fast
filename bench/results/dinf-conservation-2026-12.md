# D-infinity area conservation

How much contributing area `dinfflowdir` + `areadinf` lose, measured
2026-12-08 on Windows with `bench/dinf_planes.py`.

- taudem-fast 0.1.2, release build.
- C++ TauDEM 5.3.7, the 2016 Windows installer binaries, run without
  `mpiexec`. These predate upstream's double-precision slope change (see
  `wp-d6-dinfinity.md`), so they are not the reference for angles on real
  terrain. On these planes their angles and slopes matched taudem-fast bit for
  bit.

## Straight paths

One path of L cells on a plane with 1 m cells, edge checking off (`-nc`). The
area at the end should be L. Every grid below was bit-identical between the two
engines.

| Flow towards | L = 10,000 | L = 100,000 | L = 1,000,000 |
|---|---:|---:|---:|
| E | 10,000 | 100,000 | 1,000,000 |
| NE | 10,000 | 100,000 | not run |
| N | 9,996.326 (-0.037%) | 99,609.25 (-0.39%) | 962,817.75 (-3.7%) |
| NW | 10,000 | 100,000 | not run |
| W | 9,994.520 (-0.055%) | 99,493.53 (-0.51%) | 947,826.5 (-5.2%) |
| SW | 9,995.569 (-0.044%) | 99,560.85 (-0.44%) | not run |
| S | 10,000 | 100,000 | 1,000,000 |
| SE | 9,990.112 (-0.099%) | 99,057.27 (-0.94%) | not run |

All eight directions were also run as whole planes at 2,000 and 4,000 cells.
Diagonals longer than that run `areadinf` on one square segment at a time (see
the script).

```
python bench/dinf_planes.py --fast <taudem-fast> --cpp <TauDEM5Exe> \
    --lengths 2000 4000 10000 100000
python bench/dinf_planes.py --fast <taudem-fast> --cpp <TauDEM5Exe> \
    --lengths 1000000 --directions E N W S
```

## Real terrain

TauDEM-Test-Data `Input/Base/logan.tif` (30 m, 1,602,450 cells with angles),
filled and routed by taudem-fast. `areadinf -nc` from both engines on those
angles was bit-identical. The comparison is a Float64 accumulation of the same
angles with each cell's shares rescaled to sum to one.

| Measure | Value |
|---|---:|
| Cells flowing exactly N, W, SW or SE | 130,695 (8.16%) |
| Shares between 1e-6 and 1e-5 | 0 |
| Largest basin, `areadinf` | 18,712,934 |
| Largest basin, Float64 | 18,714,355.5 (`areadinf` is 0.0076% lower) |

```
python bench/dinf_planes.py --fast <taudem-fast> --cpp <TauDEM5Exe> \
    --lengths --dem <TauDEM-Test-Data>/Input/Base/logan.tif
```
