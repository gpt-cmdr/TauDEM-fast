# Flat levels above 2^24 and cyclic directions, December 2026

Run on 2026-12-19 on Windows: the fix against a release build of `a5db4d0`,
and C++ TauDEM 5.3.7 (the 2016 Windows binaries).

## A flat 16,860,000 levels deep

One level channel folded into 6002 x 5681 cells, ending in a level room with
blocks. It needs a second flat pass, whose surface is the first pass's levels.

| Command | `a5db4d0` | Fixed |
|---|---|---|
| `d8flowdir`, in memory | 8,137 cycles, 353,997 cells trapped, exit 0 | 0 cycles, 0 trapped |
| `d8flowdir --mode tiled`, one 8192-cell tile | refused, advising `--mode in-memory` | 0 cycles, 0 trapped |
| `dinfflowdir` + `areadinf`, in memory | 16,274 valid cells without area, exit 0 | 0 |

At 16,740,000 levels the fixed build has no cycles either. Tiled D-infinity
was not run at this size. It shares the level code with the in-memory version,
and the unit tests cover that code. C++ has no result to compare with: its
16-bit levels overflow at 32,767.

## Parity below 2^24 levels

`bench/parity.py run --rtol 0 --skip-tags ogr filegdb` on the TauDEM-Test-Data
cases Base, fts, Geographic, GDAL_unset_nodata, NoEPSG and AreaD8_data, in
memory and with `--mode tiled`. Each mode gave 44 `EXACT`, 13 `ERROR` and 1
`FAIL`, and `a5db4d0` gave the same status and cell counts on every step run
with both. The errors are positional arguments, input formats and options the
port does not support. The failure is `Geographic/areadinf-mpi-fixture`, whose
reference is a 12-rank C++ run; the 1-rank C++ reference is `EXACT`.

On a 48-million-cell synthetic DEM (`bench/make_dem.py --cols 8000 --rows 6000
--flat-frac 0.4`) `p`, `sd8`, `ang`, `slp`, `ad8` and `sca` are bit-identical to
those of `a5db4d0`.

## Cost

The same DEM, 6 threads, 4 alternating runs per build. The host was busy with
other work, so the table gives CPU time, and differences of a few percent are
not resolved.

| Command | Median CPU, before | after | Peak heap, before | after |
|---|---:|---:|---:|---:|
| `d8flowdir` | 7.88 s | 7.65 s | 441 MiB | 441 MiB |
| `d8flowdir`, tiled | 9.29 s | 9.38 s | 1,075 MiB | 1,082 MiB |
| `dinfflowdir` | 13.28 s | 13.56 s | 1,069 MiB | 1,069 MiB |
| `dinfflowdir`, tiled | 27.13 s | 27.06 s | 180 MiB | 180 MiB |
| `aread8` | 3.30 s | 3.14 s | 340 MiB | 340 MiB |
| `aread8`, tiled | 3.99 s | 3.95 s | 195 MiB | 194 MiB |
| `areadinf` | 9.66 s | 9.22 s | 491 MiB | 491 MiB |
| `areadinf`, tiled | 16.76 s | 16.74 s | 228 MiB | 228 MiB |
