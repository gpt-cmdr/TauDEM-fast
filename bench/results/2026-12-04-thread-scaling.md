# Thread-Scaling & Peak-Memory Benchmark: taudem-fast 0.1.1 vs C++ TauDEM 5.3.7 (2026-12-04)

This benchmark measures published **`taudem-fast 0.1.1`** (PyPI `win_amd64` wheel, SHA-256 `01847eee…`) across `RAYON_NUM_THREADS` = **`1, 2, 4, 6, 8`** against reference **C++ TauDEM 5.3.7 + MS-MPI** on five public DEMs spanning **1.64 M to 608.1 M cells** — reusing the real LiDAR terrains from the earlier [CLB-t3 LiDAR campaign](clb-t3-real-lidar-2026-11.md) and [WhiteboxTools comparison](whitebox-2026-12.md), plus the official `TauDEM-Test-Data` `logan.tif` reference DEM.

Both wall-clock time and peak memory (Windows kernel `PeakWorkingSetSize` for `taudem-fast` and summed worker `PeakWorkingSetSize` across MPI ranks for C++ TauDEM 5.3.7) were recorded in one quiet-host session on `CLB-04`. Every tested `(dataset, mode, thread count)` combination was verified **100% cross-thread exact** across `1–8` threads (`0` differing cells, `0` nodata-mask mismatches; byte-identical output files across `1–8` threads within each mode). Against C++ TauDEM 5.3.7 on the four terrains where C++ finished (`logan`, `muncie`, `spring_creek`, `ras70_mosaic`), all raster and network outputs matched exactly except for two documented items: (1) on `logan`, `3` of `3,592` `net.dbf` `Slope` values differed by `1e-12` in published `0.1.1` (fixed on `main` in PR #7), and (2) the single CLB-04 C++ `5.3.7` `D8FlowDir` run on `muncie` emitted a single-row `5,908`-cell `NaN` artifact in `sd8.tif` caused by uninitialized `fact[m][0]` heap memory in upstream `src/d8.cpp` (five fresh C++ `5.3.7` control runs all matched `taudem-fast 0.1.1` `EXACT`, `0` differing cells). Details are in [Output Equivalence Verification](#output-equivalence-verification-524-checks).

![TauDEM-fast 0.1.1 thread scaling, speedup vs C++ TauDEM 5.3.7, parallel efficiency, and peak memory on public DEMs](../../docs/assets/taudem-fast-thread-scaling.png)

## Headline Summary (Fused `pipeline`: PitRemove → D8FlowDir → AreaD8)

All `taudem-fast` times are wall-clock medians of `n = 5` interleaved rounds after one discarded warm-up round (`--mode in-memory`, writing `fel`, `p`, `sd8`, and `ad8`). Peak memory is reported in **GiB** (`1 GiB = 1,024 MiB = 2^30` bytes). C++ TauDEM 5.3.7 ran at `4` MPI ranks on all five terrains (and across all `1, 2, 4, 6, 8` ranks on Logan and Spring Creek).

| Dataset (public) | Cells | Flat % | C++ 5.3.7 (4r) | C++ Peak RAM | `taudem-fast` 1T | 2T | 4T | 6T | 8T | Speedup vs C++ (1T → 8T) | Scaling vs 1T (4T / 6T / 8T) | Efficiency `T₁/(p·Tₚ)` (4T / 6T / 8T) | `taudem-fast` Peak RAM (1T → 8T) | RAM vs C++ |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Logan, UT (`logan.tif`) | 1,635,100 | 1.3% | 1.044 s *(n=5)* | 0.128 GiB | 0.397 s | 0.286 s | 0.243 s | 0.241 s | 0.248 s | 2.6× → 4.2× | 1.63× / 1.65× / 1.60× | 40.8% / 27.5% / 20.0% | 0.030 → 0.033 GiB | −74% |
| Muncie, IN (HEC-RAS ex.) | 35,813,896 | 73.0% | 1,781.89 s *(n=1)* | 1.507 GiB | 8.504 s | 4.699 s | 2.761 s | 2.187 s | 1.973 s | 209.5× → **903.1×** | 3.08× / 3.89× / 4.31× | 77.0% / 64.8% / 53.9% | 0.361 → 0.369 GiB | −76% |
| Spring Creek, IL (3DEP) | 55,537,740 | 12.7% | 248.74 s *(n=3)* | 1.764 GiB | 10.063 s | 5.417 s | 3.125 s | 2.423 s | 2.213 s | 24.7× → **112.4×** | 3.22× / 4.15× / 4.55× | 80.5% / 69.2% / 56.8% | 0.484 → 0.490 GiB | −72% |
| HEC-RAS 7.0 mosaic | 83,247,540 | 16.8% | 908.30 s *(n=1)* | 3.315 GiB | 20.711 s | 9.682 s | 5.432 s | 4.183 s | 3.694 s | 43.9× → **245.9×** | 3.81× / 4.95× / 5.61× | 95.3% / 82.5% / 70.1% | 0.742 → 0.753 GiB | −77% |
| Lake Maurepas, LA (eBFE)* | 608,148,441 | 48.4% | >1,630 s cap* | 19.610 GiB (partial)* | 129.758 s | 65.109 s | 37.253 s | 28.086 s | 24.940 s | >65× cap* (>433× vs 3h) | 3.48× / 4.62× / 5.20× | 87.1% / 77.0% / 65.0% | 5.167 → 5.180 GiB | −74%* |

*\*Lake Maurepas C++ TauDEM 5.3.7 (4 ranks): `PitRemove` completed in `430.07 s` (`19.610 GiB` peak working set) and `D8FlowDir` hit the `1,200 s` timeout cap (`17.572 GiB` peak working set; `AreaD8` did not run), giving a `>1,630 s` lower bound in this window (and `>10,800 s` in the earlier 3 h Linux run). The `19.610 GiB` C++ peak and `−74%` RAM comparison reflect that observed partial run, not a completed 3-step chain.*

### Key Takeaways

1. **Speedup vs C++ TauDEM 5.3.7:** On real LiDAR terrains (`35.8 M–83.2 M` cells), `taudem-fast 0.1.1` is **24.7×–209.5×** faster on 1 thread, **79.6×–645.3×** faster on 4 threads, **102.7×–814.7×** faster on 6 threads, and **112.4×–903.1×** faster on 8 threads. On 608 M Lake Maurepas, `taudem-fast` finishes in **`24.94 s`** at 8 threads (`28.09 s` at 6 threads) where C++ TauDEM exceeds 20 minutes in this window (and 3 hours on Linux).
2. **Strong scaling through 6 threads:** Across the four real LiDAR terrains (`35.8 M–608.1 M` cells), scaling rises from `3.08×–3.81×` at 4 threads (`77%–95%` efficiency) to **`3.89×–4.95×` at 6 threads (`65%–83%` efficiency)** and `4.31×–5.61×` at 8 threads (`54%–70%` efficiency). Moving from 4 to 6 threads cuts wall time by **`21%–25%`** (e.g., `37.25 s → 28.09 s` on Lake Maurepas), while moving from 6 to 8 threads adds `+33%` more cores for only **`9%–12%`** faster wall time (and is slightly slower on 1.64 M `logan`, `0.241 s → 0.248 s`).
3. **Recommended typical thread count:** On an 8+ core workstation, **`RAYON_NUM_THREADS=6`** is typically the best single-job balance of speed and parallel efficiency — capturing **`88%–91%`** of 8-thread fused-pipeline speed (`86%–99%` across all seven standalone tools on `36 M–608 M` terrains, and `87.5%–98.5%` on the `83.2 M` HEC-RAS 7.0 mosaic) at **`65%–83%`** efficiency while leaving cores free for the OS and I/O. As **practical guidance** rather than a directly measured optimum (concurrent multi-terrain batches were not directly benchmarked, and only one benchmarked DEM was under `5 M` cells), **`RAYON_NUM_THREADS=4`** is typically preferred for concurrent batches on shared hosts — where `36 M–608 M` LiDAR terrains retain **`77%–95%`** fused-pipeline efficiency — as well as for smaller `< 5 M`-cell DEMs (where parallel efficiency drops quickly, e.g., `40.8%` at 4T on `1.64 M` Logan) and `streamnet`/`areadinf`-dominated runs. Treat these settings as **typical, not universal**: optimal thread count varies with DEM size, flat fraction, host core count, memory bandwidth, and job concurrency.
4. **Peak memory (fused D8 pipeline):** `taudem-fast 0.1.1` fused `pipeline` uses **`72%–77%` less peak working set than 4-rank C++ TauDEM 5.3.7** on the four completed DEMs (`0.75 GiB` vs `3.32 GiB` on 83.2 M RAS 7.0 mosaic) and `−74%` against the highest observed peak (`19.61 GiB`) before timeout on the partial C++ run for 608 M Lake Maurepas (`5.18 GiB`), while remaining **flat across `1–8` threads** (`+0.25%` to `+2.2%` on `36M–608M` terrains). By contrast, C++ TauDEM's aggregate peak working set grows with every added MPI rank (`+35%` from 1r to 8r on Spring Creek; `+207%` on Logan). (Standalone `pitremove` exhibits a one-time peak-RAM step from `1T` to `2T` when tile-parallel Priority-Flood activates — e.g., `0.161 → 0.240 GiB` on Muncie and `2.60 → 3.71 GiB` on Lake Maurepas — noted in item 5; C++ D-infinity memory was not measured.)
5. **Superlinear `pitremove` scaling at 2 threads:** On `ras70_mosaic` (`83.2 M`) and `lake_maurepas` (`608.1 M`), standalone `pitremove` accelerates **`2.77×`** and **`2.67×`** from 1 to 2 threads (`139%` and `134%` efficiency), lifting `ras70_mosaic`'s fused pipeline to `107%` efficiency at 2T. At `T = 1`, `taudem-fast` runs whole-grid Priority-Flood (one large heap across the whole raster); at `T >= 2`, it switches to Barnes (2016) `512×512` tile-parallel Priority-Flood, keeping per-tile working sets inside CPU L2/L3 caches (with a one-time `pitremove` peak-RAM step from `2.60 → 3.71 GiB` on Lake Maurepas, still below `d8flowdir`'s `5.17 GiB` peak).

## Per-Step Breakdown (All 7 Ported Tools)

On the three completed LiDAR C++ chains, C++ TauDEM spends **`89.8%–99.6%`** of total 3-step wall time in `D8FlowDir` flat resolution (`1,774.8 s` of `1,781.9 s` on Muncie; `864.7 s` of `908.3 s` on RAS 7.0 mosaic; `223.3 s` of `248.7 s` on Spring Creek; on 608 M Lake Maurepas C++ `PitRemove` finished in `430.1 s` and `D8FlowDir` stopped at the `1,200 s` cap with `AreaD8` unrun). Because `taudem-fast` replaces iterative flat scanning with level-synchronous breadth-first distance fields, `d8flowdir` drops to `39%–58%` of separate-chain time, balancing the three raster stages.

![Per-step stage time share and 7-tool thread scaling on HEC-RAS 7.0 mosaic](../../docs/assets/taudem-fast-per-step-scaling.png)

### Separate 3-Step Chain (`pitremove` + `d8flowdir` + `aread8`)

| Dataset | Step | C++ 5.3.7 (4r) | C++ Peak RAM | `taudem-fast` 1T | 2T | 4T | 6T | 8T | 8T vs 1T | Eff. (6T / 8T) | `taudem-fast` Peak RAM (1T → 8T) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Muncie (35.8M) | `pitremove` | 3.761 s | 1.262 GiB | 1.729 s | 0.975 s | 0.562 s | 0.455 s | 0.428 s | 4.04× | 63% / 51% | 0.161 → 0.240 GiB |
| Muncie (35.8M) | `d8flowdir` | 1,774.846 s | 1.507 GiB | 5.139 s | 2.813 s | 1.705 s | 1.376 s | 1.249 s | 4.11× | 62% / 51% | 0.359 → 0.367 GiB |
| Muncie (35.8M) | `aread8` | 3.277 s | 0.860 GiB | 2.090 s | 1.159 s | 0.685 s | 0.553 s | 0.473 s | 4.41× | 63% / 55% | 0.278 → 0.281 GiB |
| Muncie (35.8M) | **Separate 3-step** | **1,781.885 s** | **1.507 GiB** | **8.981 s** | **4.952 s** | **2.953 s** | **2.401 s** | **2.137 s** | **4.20×** | **62% / 53%** | **0.359 → 0.367 GiB** |
| Spring Creek (55.5M) | `pitremove` | 21.319 s | 1.764 GiB | 4.134 s | 2.190 s | 1.302 s | 1.020 s | 0.879 s | 4.70× | 68% / 59% | 0.248 → 0.353 GiB |
| Spring Creek (55.5M) | `d8flowdir` | 223.313 s | 1.439 GiB | 4.081 s | 2.349 s | 1.384 s | 1.077 s | 0.961 s | 4.25× | 63% / 53% | 0.484 → 0.491 GiB |
| Spring Creek (55.5M) | `aread8` | 4.119 s | 1.117 GiB | 2.304 s | 1.337 s | 0.803 s | 0.632 s | 0.593 s | 3.89× | 61% / 49% | 0.371 → 0.375 GiB |
| Spring Creek (55.5M) | **Separate 3-step** | **248.737 s** | **1.764 GiB** | **10.552 s** | **5.879 s** | **3.482 s** | **2.734 s** | **2.433 s** | **4.34×** | **64% / 54%** | **0.484 → 0.491 GiB** |
| RAS 7.0 mosaic (83.2M) | `pitremove` | 36.912 s | 3.315 GiB | 8.478 s | 3.058 s | 1.696 s | 1.313 s | 1.167 s | 7.26× | 108% / 91% | 0.365 → 0.521 GiB |
| RAS 7.0 mosaic (83.2M) | `d8flowdir` | 864.701 s | 2.250 GiB | 8.505 s | 4.666 s | 2.676 s | 2.110 s | 1.856 s | 4.58× | 67% / 57% | 0.740 → 0.748 GiB |
| RAS 7.0 mosaic (83.2M) | `aread8` | 6.690 s | 1.789 GiB | 4.567 s | 2.549 s | 1.480 s | 1.142 s | 0.999 s | 4.57× | 67% / 57% | 0.543 → 0.548 GiB |
| RAS 7.0 mosaic (83.2M) | **Separate 3-step** | **908.302 s** | **3.315 GiB** | **21.626 s** | **10.283 s** | **5.867 s** | **4.570 s** | **4.156 s** | **5.20×** | **79% / 65%** | **0.740 → 0.748 GiB** |
| Lake Maurepas (608.1M) | `pitremove` | 430.065 s | 19.610 GiB | 46.778 s | 17.489 s | 9.465 s | 6.859 s | 5.950 s | 7.86× | 114% / 98% | 2.598 → 3.716 GiB |
| Lake Maurepas (608.1M) | `d8flowdir` | >1,200 s cap | 17.572 GiB | 62.324 s | 35.286 s | 20.880 s | 16.534 s | 15.247 s | 4.09× | 63% / 51% | 5.167 → 5.179 GiB |
| Lake Maurepas (608.1M) | `aread8` | — | — | 25.713 s | 14.418 s | 8.450 s | 6.631 s | 5.910 s | 4.35× | 65% / 54% | 3.472 → 3.480 GiB |
| Lake Maurepas (608.1M) | **Separate 3-step** | **>1,630 s cap** | **19.610 GiB (partial)\*** | **134.878 s** | **67.209 s** | **38.902 s** | **30.235 s** | **27.063 s** | **4.98×** | **74% / 62%** | **5.167 → 5.179 GiB** |

Fused `taudem-fast pipeline` beats the separate 3-step chain by **`4%–11%`** across `35.8 M–608.1 M` cells (`24.94 s` vs `27.06 s` at 8T on Lake Maurepas; `3.69 s` vs `4.16 s` on RAS 7.0 mosaic) by avoiding intermediate GeoTIFF re-reads and process launches.

### Stream Definition, Watershed (`threshold`, `streamnet --emulate-ranks 4`), and D-Infinity (`dinfflowdir`, `areadinf`)

| Dataset (threshold) | Step | C++ 5.3.7 (4r) | C++ Peak RAM | `taudem-fast` 1T | 2T | 4T | 6T | 8T | 8T vs 1T | 6T % of 8T | `taudem-fast` Peak RAM (8T) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Logan (200 cells) | `threshold` | 0.179 s | 0.092 GiB | 0.050 s | 0.048 s | 0.036 s | 0.048 s | 0.048 s | 1.05× | 99% | 0.025 GiB |
| Logan (200 cells) | `streamnet` | 0.513 s | 0.160 GiB | 0.180 s | 0.165 s | 0.157 s | 0.152 s | 0.151 s | 1.19× | 100% | 0.058 GiB |
| Logan | `dinfflowdir` | —* | — | 0.388 s | 0.236 s | 0.150 s | 0.137 s | 0.138 s | 2.80× | 101% | 0.047 GiB |
| Logan | `areadinf` | —* | — | 0.239 s | 0.196 s | 0.172 s | 0.168 s | 0.168 s | 1.42× | 100% | 0.033 GiB |
| Muncie (1 km²) | `threshold` | 0.712 s | 0.479 GiB | 0.466 s | 0.275 s | 0.197 s | 0.159 s | 0.155 s | 3.00× | 98% | 0.157 GiB |
| Muncie (1 km²) | `streamnet` | 2.742 s | 1.494 GiB | 1.710 s | 1.347 s | 1.150 s | 1.114 s | 1.095 s | 1.56× | 98% | 0.315 GiB |
| Muncie | `dinfflowdir` | —* | — | 9.634 s | 8.180 s | 7.401 s | 7.157 s | 7.084 s | 1.36× | 99% | 0.834 GiB |
| Muncie | `areadinf` | —* | — | 5.176 s | 4.190 s | 3.682 s | 3.533 s | 3.432 s | 1.51× | 97% | 0.412 GiB |
| Spring Creek (1 km²) | `threshold` | 0.978 s | 0.699 GiB | 0.628 s | 0.377 s | 0.279 s | 0.234 s | 0.207 s | 3.03× | 89% | 0.207 GiB |
| Spring Creek (1 km²) | `streamnet` | 4.415 s | 2.268 GiB | 2.389 s | 1.849 s | 1.561 s | 1.504 s | 1.484 s | 1.61× | 99% | 0.436 GiB |
| Spring Creek | `dinfflowdir` | —* | — | 9.308 s | 5.877 s | 4.060 s | 3.463 s | 3.178 s | 2.93× | 92% | 1.152 GiB |
| Spring Creek | `areadinf` | —* | — | 5.714 s | 4.620 s | 4.060 s | 3.835 s | 3.768 s | 1.52× | 98% | 0.565 GiB |
| RAS 7.0 mosaic (1 km²) | `threshold` | 1.466 s | 1.005 GiB | 1.020 s | 0.582 s | 0.375 s | 0.326 s | 0.301 s | 3.39× | 92% | 0.336 GiB |
| RAS 7.0 mosaic (1 km²) | `streamnet` | 7.699 s | 3.364 GiB | 3.977 s | 3.042 s | 2.634 s | 2.541 s | 2.500 s | 1.59× | 98% | 0.669 GiB |
| RAS 7.0 mosaic | `dinfflowdir` | —* | — | 19.838 s | 12.922 s | 9.113 s | 7.915 s | 7.479 s | 2.65× | 94% | 1.639 GiB |
| RAS 7.0 mosaic | `areadinf` | —* | — | 12.242 s | 9.865 s | 8.649 s | 8.265 s | 8.145 s | 1.50× | 99% | 0.917 GiB |

*\*D-infinity C++ reference was not run on TauDEM 5.3.7 because 5.3.7 uses single-precision VSLOPE while `taudem-fast` matches TauDEM 5.5.0 double-precision VSLOPE (see [wp-d6-dinfinity-delineate-2026-12.md](wp-d6-dinfinity-delineate-2026-12.md)). Full 5-step D8 delineation (`pitremove + d8flowdir + aread8 + threshold + streamnet`) totals at 6T/8T vs C++ 4r: Logan `0.51 / 0.52 s` vs `1.74 s` (`3.4×`), Muncie `3.66 / 3.40 s` vs `1,785.3 s` (`488× / 525×`), Spring Creek `4.47 / 4.12 s` vs `254.1 s` (`57× / 62×`), RAS 7.0 mosaic `7.43 / 6.82 s` vs `917.5 s` (`124× / 134×`).*

### C++ TauDEM 5.3.7 MPI Rank Scaling (Logan & Spring Creek)

| Dataset | MPI Ranks | `n` | Chain 3-Step Wall | Scaling vs 1r | Efficiency `T₁/(p·Tₚ)` | Summed Peak RAM | `taudem-fast` Fused (same workers) | Speedup (same workers) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Logan (1.64M) | 1 | 5 | 1.611 s | 1.00× | 100.0% | 0.067 GiB | 0.397 s | 4.1× |
| Logan (1.64M) | 2 | 5 | 1.180 s | 1.37× | 68.3% | 0.089 GiB | 0.286 s | 4.1× |
| Logan (1.64M) | 4 | 5 | 1.044 s | 1.54× | 38.6% | 0.128 GiB | 0.243 s | 4.3× |
| Logan (1.64M) | 6 | 5 | 1.042 s | 1.55× | 25.8% | 0.167 GiB | 0.241 s | 4.3× |
| Logan (1.64M) | 8 | 5 | 1.174 s | 1.37× | 17.2% | 0.206 GiB | 0.248 s | 4.7× |
| Spring Creek (55.5M) | 1 | 1 | 713.783 s | 1.00× | 100.0% | 1.462 GiB | 10.063 s | 70.9× |
| Spring Creek (55.5M) | 2 | 1 | 374.389 s | 1.91× | 95.3% | 1.584 GiB | 5.417 s | 69.1× |
| Spring Creek (55.5M) | 4 | 3 | 248.737 s | 2.87× | 71.7% | 1.764 GiB | 3.125 s | 79.6× |
| Spring Creek (55.5M) | 6 | 1 | 181.422 s | 3.93× | 65.6% | 1.897 GiB | 2.423 s | 74.9× |
| Spring Creek (55.5M) | 8 | 1 | 147.390 s | 4.84× | 60.5% | 1.979 GiB | 2.213 s | 66.6× |

## Output Equivalence Verification (524 Checks)

Every `(dataset, mode, thread count)` combination from Round 5 was checked at **`atol = 0, rtol = 0`** using `bench/rastercompare.py` and `bench/streamnet_compare.py`:

- **Cross-thread determinism (`1, 2, 4, 6, 8` threads) — 100% PASS across all 5 DEMs and all 7 tools:**
  - Every fused `pipeline` output (`fel`, `p`, `sd8`, `ad8`) across `1, 2, 4, 6, 8` threads is **`EXACT` (`0` differing cells, `0` nodata-mask mismatches) and file-level byte-identical (`SHA-256` match)** on all five terrains including 608 M Lake Maurepas (`373,507,220` valid cells).
  - Every separate-mode raster (`fel`, `p`, `sd8`, `ad8`) matches fused `1T` **`EXACT`** (`0` differing cells, `0` mask mismatches) at every thread count.
  - Every extra-tool output (`src`, `ord`, `w`, `ang`, `slp`, `sca`, `tree.dat`, `coord.dat`, `net.shp`) across `1, 2, 4, 6, 8` threads is **`EXACT` and byte-identical**.
- **Reference parity vs C++ TauDEM 5.3.7 (4 MPI ranks) on all 4 completed DEMs (`logan`, `muncie`, `spring_creek`, `ras70_mosaic`) at every thread count (`1–8`):**
  - **Spring Creek & HEC-RAS 7.0 mosaic:** All 7 rasters (`fel`, `p`, `sd8`, `ad8`, `src`, `ord`, `w`), `tree.dat`, `coord.dat`, and `net.shp` (geometry, attributes, schema, CRS) are **`EXACT`** at all 5 thread counts.
  - **Logan (`thresh = 200`):** All 7 rasters, `tree.dat`, `coord.dat`, and `net.shp` geometries/CRS/schema are **`EXACT`** at all 5 thread counts. In `net.dbf`, exactly `3` of `3,592` links differ in `Slope` by `1.0000056e-12` (one unit in the 12th decimal) — the known `taudem-fast 0.1.1` DBF formatting difference documented in `taudem-fast-validation` and already fixed on `main` by PR #7.
  - **Muncie (`35.8 M` cells, `73%` flat):** `fel`, `p`, `ad8`, `src`, `ord`, `w`, `tree.dat`, `coord.dat`, and `net.shp` (`21` features) are **`EXACT`** at all 5 thread counts. In the single CLB-04 C++ 5.3.7 `D8FlowDir` run, C++ `sd8.tif` showed `5,908` extra nodata (`NaN`) cells while all remaining `35,557,808` cells matched `max_abs_diff = 0.0`. Root-cause inspection traced this to an upstream C++ TauDEM uninitialized-memory bug in `src/d8.cpp:371-376` (`fact[m] = new double[9]` initializes only `k = 1..8`, leaving `fact[m][0]` uninitialized heap memory, which `calcSlope()` multiplies by `0.0` at `src/d8.cpp:173` for flat cells with `flowDir == 0`; when uninitialized heap bytes in one row represent `Inf`/`NaN`, `0.0 * fact[j][0]` writes `NaN` across that row's flat cells — the same mechanism behind the previously documented `-0.0` vs `+0.0` flat-slope nondeterminism). Five fresh control runs of the same C++ 5.3.7 `D8FlowDir` binary on Muncie all matched `taudem-fast 0.1.1` `sd8.tif` **`EXACT`** (`35,563,716 / 35,563,716`, `0` mask mismatch, `0` value diff).

## Protocol, Host, and Provenance

- **Host:** Quiet performance workstation `CLB-04` (Windows 11 Pro `10.0.26300`, Intel Xeon W-1370P @ 3.60 GHz, 8 cores / 8 logical CPUs, 24 GiB RAM, dedicated 600 GB virtio-SCSI NVMe volume `B:\Bench`, High Performance power plan, Defender real-time on with `B:\Bench` path exclusion).
- **Quiet-host window:** Locked via `B:\Bench\locks\taudem-fast-scaling-20261204.lock`, entered via `Enter-QuietHost.ps1` as `NT AUTHORITY\SYSTEM` (`quiet-enter-20261204T072943Z.json`, 60/60 background tasks disabled, 3/3 services stopped) and hypervisor CPU governor pinned to `8× performance/performance`. Restored cleanly at window end (`8× powersave/balance_performance`, `quiet-exit-20261204T113337Z.json`, 60/60 tasks and 3/3 services restored, lock released).
- **Session timestamps:** `2026-12-04T07:31:00Z` to `2026-12-04T11:33:19Z` UTC. Median pre-run host CPU load across all timed runs was **`8.3%`** (`p90 = 15.9%`). Fused-pipeline IQR/median spread was `0.24%–4.32%` on `1.6M–83.2M` terrains (up to `6.95%` at 8T on Spring Creek / Maurepas).
- **Binaries & software:**
  - `taudem-fast 0.1.1` (PyPI `win_amd64` wheel), SHA-256 `01847eee847c564bb40b24adfc2a7f8d8f766f53a96743bb5266c9d3016e9063`.
  - C++ TauDEM `5.3.7` + MS-MPI `mpiexec.exe` (`161d18ac…`): `PitRemove.exe` `a3087a95…`, `D8FlowDir.exe` `389f6a9c…`, `AreaD8.exe` `b22307e1…`, `Threshold.exe` `3527f1da…`, `StreamNet.exe` `9410b345…`.
  - Python `3.12.15`, `psutil 7.2.2`, `rasterio 1.5.2`, `numpy 2.5.5`, `geopandas 1.2.1`.
- **Input DEM SHA-256:**
  - `logan.tif` (`985 × 1,660`, EPSG:26912, 30 m): `d3394b4906d5baa2499969c5c9713ca04d8f8b69ba7beac782add92a198bbb7d`
  - `Terrain.muncie_clip.tif` (`7,892 × 4,538`, EPSG:2965, 5 ft): `c7533a37694df0621b9422b87755bc441c3837bd222956002116e7a5731d378f`
  - `SpringCreek.terrain.tif` (`10,323 × 5,380`, EPSG:5070, 3 m): `1f40dfc1b1c4f85ca70d0cedfa6ed9f961f48b4a467e0d52fec34c311d824e72`
  - `Terrain.dem_mosaic_5070_basin_extent.tif` (`11,630 × 7,158`, EPSG:5070, 3 m): `eb5b7d095b807b92946270be37563579ee6ce13c13d0ca1065bece44b92c16c2`
  - `Terrain.LakeMaurepasDEM.tif` (`27,477 × 22,133`, EPSG:6479, 9.84 ft): `881b4dd01c7fe40496768d933f4e788ceb38fa8763f518f15a588c605f3e26ed`
- **Reproduce figures:** `python bench/generate_taudem_scaling_figure.py` (embedded verified dataset; pass `--summary-json <path>` to render from raw `summary.json`).
