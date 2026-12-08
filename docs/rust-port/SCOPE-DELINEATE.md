# TauDEM-fast Phase 2 Scope: End-to-End Pure-Rust Delineation Engine

**Status:** Implemented: `taudem-fast delineate` and `polygonize` shipped in v0.1.0. This is the design written before the code, kept as a record. Some flag names below never shipped (`--stream-threshold-cells` is `--thresh`, `--out-dir` is `--out`; `--threads`, `--four-way`, `--dual-edge`, `--edge-out`, `--write-taudem-vectors` and `--compat-dbf-rounding` do not exist). Use the [command reference](../../rust/README.md#fused-delineation-for-fim-commander) for current behavior.  
**Repository:** `G:\GH\TauDEM` (`main` @ `b792f8c`, crate `taudem-fast`)\
**I/O Library:** `CLB-Engineering-Corporation/terrio` (`main` @ `997b3a8`)  
**Consumer:** `fim-commander` (`src/fim_commander/methods/rog/delineate.py`, `stages.py`, `huc8_clip.py`, `schemas.py`; post-PRs #676, #677, #680)  
**Preceding Design Docs:** `docs/rust-port/SCOPE.md`, `docs/rust-port/STREAMING.md`, `bench/results/clb-t3-real-lidar-2026-11.md`

---

## 1. Executive Summary & Goal

Phase 1 of `taudem-fast` achieved bit-exact parity with C++ TauDEM on `PitRemove`, `D8FlowDir`, and `AreaD8` (in-memory at ~8.3–9.3 B/cell, 111×–1,054× faster than C++; and tiled streaming up to 3.99B cells in 201 s at 7.34 GiB peak RSS).

Integrating only those three D8 steps into `fim-commander` (PR #676, PR #677) exposed where the remaining wall time sits:
- **Upper Guadalupe (76.8M cells):** D8 steps dropped from 40.44 s to 6.03 s, yet full stage wall time dropped only from 153.56 s to 119.55 s — **~113 s** remains in C++/MPI `Threshold` + `StreamNet` + Python raster/polygon normalization (`rasterio.features.shapes()` + `geopandas.dissolve()`) + COG/GeoParquet writing.
- **Middle Guadalupe (601.3M cells, 10,109 catchments):** D8 steps dropped from 1,282.58 s to 36.45 s; the unported downstream steps dominate both wall time and memory (Python `read_taudem_outputs` holds multiple full float32/int32 grids simultaneously).

**Phase 2 Goal:** Build a pure-Rust, zero-MPI, zero-GDAL end-to-end delineation engine (`taudem-fast delineate`, plus standalone parity CLIs `threshold`, `streamnet`, `dinfflowdir`, `areadinf`) that turns a DEM directly into every raster, vector, and QA product required by `fim-commander`'s `taudem-delineate` stage — in a single process, reading the DEM once, streaming under a fixed `--max-memory` cap from $10^8$ to $4\times 10^9+$ cells.

### End-to-End Dataflow

```
DEM (.tif) [+ optional parent_mesh / subject_area polygons for QA]
  │
  ▼ [Read DEM once]
PitRemove ──► filled_dem (COG f32, -9999)
  │
  ├──► D8FlowDir ──► d8 p, sd8 ──► flow_direction (COG f32, -9999) [if method=d8]
  │      │
  │      ▼ [WP-D1: single pass, both unchecked & checked]
  │    Dual AreaD8 ──► ad8_unchecked (f32) + ad8_edge_flag (1 bit/cell)
  │      │               ├──► flow_accumulation_sqmi (COG f32) [if method=d8]
  │      │               ├──► edge_contamination (COG f32)     [if method=d8]
  │      │               └──► Threshold (-thresh) ──► stream_mask (i16)
  │      │
  │      ▼ [WP-D2: sparse stream graph + exact N-rank emulation + parallel -w]
  │    StreamNet ──► original_strahler_order (i16), catchment_labels (i32)
  │                    ├──► [optional] stream_tree.dat, stream_coordinates.dat, streams.shp
  │                    └──► in-memory LinkTable + polylines
  │                           ├──► streams.geoparquet   [WP-D3]
  │                           └──► outlets.geoparquet   [WP-D3]
  │
  │      ▼ [WP-D3: single-pass / tiled 4-connected half-edge polygonizer + dissolve]
  │    Catchment Polygonize (from catchment_labels + edge_flag + LinkTable)
  │      ├──► subcatchments.geoparquet (exact canonical parity with shapes()+dissolve)
  │      └──► edge QA cell counts (whole_grid + all_touched AOI masks) ──► qa.json
  │
  └──► [WP-D6, only if method=dinfinity]
       DinfFlowDir ──► dinf ang, slp ──► flow_direction (COG f32, -9999)
         │
         ▼ [single pass, both unchecked & checked]
       Dual AreaDinf ──► sca_unchecked + dinf_edge_flag
                           ├──► flow_accumulation_sqmi (COG f32)
                           └──► edge_contamination (COG f32) + edge flags for subcatchments/QA
```

### Fixed User Decisions (Non-Negotiable Constraints)

1. **Exact MPI-rank link numbering (`--emulate-ranks N`):** Rust `streamnet` and `delineate` must reproduce C++ TauDEM's exact `LINKNO`, `WSNO`, `DSLINKNO`, `USLINKNO1/2`, `-w` labels, and `tree.dat` / `coord.dat` / `streams.shp` record order for any given MPI rank count `N` (default `8` in `fim-commander`, configurable via `--emulate-ranks N`), while computing with Rust threads/tiles however is fastest.
2. **Exact canonical catchment polygon parity:** Rust catchment polygons must equal legacy `rasterio.features.shapes()` + `geopandas.dissolve(by="terrain_stream_id")` after geometry normalization (`shapely.normalize(a).equals_exact(shapely.normalize(b), tolerance=0.0)`), with identical `area_sqmi`, labels, Strahler order, downstream IDs, and `edge_contaminated` flags. Byte-identical WKB is not required.

---

## 2. Locked Technical Specifications

### 2.1 Exact Audit of What Depends on MPI Rank Count `N` in C++ `streamnet`

Audited line-by-line against `G:\GH\TauDEM\src\streamnet.cpp`, `src\linklib.h`, and `src\linearpart.h`.

#### Row-Strip Partitioning (`linearpart.h:132-135`)
Given raster dimensions `(TotalX, TotalY)` and `N` ranks (`r = 0..N-1`):
- `base_ny = TotalY / N` (integer floor division).
- Rank `r < N - 1` owns global rows `[r * base_ny, (r + 1) * base_ny)`.
- Rank `N - 1` owns global rows `[(N - 1) * base_ny, TotalY)` (absorbs `TotalY % N`).
- Note: if `N > TotalY`, `base_ny == 0` in C++ (ranks `0..N-2` have `ny == 0` and rank `N-1` owns all rows); clamp/reproduce identically.

#### Dependency Classification Matrix

| Output / Quantity | Depends on `N`? | Exact Mechanism in C++ Source |
|---|---|---|
| Pass 1 `lengths` (distance to outlet) | **No** | Deterministic D8 downstream accumulation (`streamnet.cpp:544-671`). |
| Strahler order raster `-ord` (`original_strahler_order.tif`) | **No** | Pure function of stream DAG (`streamnet.cpp:839-862, 1461-1468`). Off-stream cells are always `0` (even on DEM nodata!); stream cells are `(i16)order`. |
| Link topology (split points, vertex chains, `strmOrder`, `Magnitude`, `Length`, `StraightL`, `strmDrop`, `Slope`, `USContArea`, `DSContArea`, `DOUTSTART`, `DOUTEND`, `DOUTMID`, `DSNODEID`, `USLINKNO1/2` slot ordering) | **No** | At `k > 1` junctions (`streamnet.cpp:839-862`), incoming neighbors are scanned in `m = 1..8` order and sorted by `nOrder` via 2-pass bubble sort with strict `>` (stable on ties). Highest-order tributary (tie broken by largest `m`) becomes `u1`, second becomes `u2`, remaining merge `k-3` down to `0`. |
| **`LINKNO`, `WSNO`, `DSLINKNO`, `USLINKNO1`, `USLINKNO2` integer IDs** | **YES** | Rank `r` maintains static `LAST_ID = -1` (`linklib.h:436-485`). The `c`-th link created on rank `r` (0-indexed) gets **`Id = r + c * N`**. Both the owning rank `r` of a link's birth cell AND its creation ordinal `c` within rank `r` depend on `N` via round-synchronous strip-crossing waves (`streamnet.cpp:673-1069`). |
| **Watershed raster `-w` (`catchment_labels.tif`)** | **YES** (relabeling only) | Exact same cell partition, labeled by `wsGrid` = `LINKNO(N)` of the receiving link (`streamnet.cpp:1350-1378`). With `-sw` (`ordert == 0`), all catchment cells are `1` (`N`-independent). |
| **`tree.dat` row order, `coord.dat` row order, `tree.dat` coord start/end indices, and `streams.shp` feature/FID order** | **YES** | Each rank keeps its links in a **LIFO singly-linked list** (`linkSetInsert` prepends at `head`, `linklib.h:122-126, 432`). When a link crosses from rank `r` to `r±1`, `sendLink` removes it (`takeOut`) from `r`'s `linkSet` and `recvLink` prepends it to the receiver's `linkSet` (`streamnet.cpp:979-1017`: all downward sends `r -> r+1` occur first in FIFO `linkQ` order, then all upward sends `r -> r-1`). At write time (`streamnet.cpp:1164-1258`), rank `0` emits its `linkSet` head-to-tail, then receives and emits rank `1`'s head-to-tail, ..., rank `N-1`. Every link is emitted by the rank where it **terminates**, in reverse order of arrival/creation there! |
| `subcatchments.geoparquet` row order | **No** (IDs yes) | `geopandas.dissolve(by="terrain_stream_id").reset_index()` sorts rows ascending by `terrain_stream_id` (`LINKNO(N)`). |
| `streams.geoparquet` and `outlets.geoparquet` row order | **YES** | Inherit `streams.shp` feature order directly (`delineate.py:228-295`). |

#### Exact Sparse Simulation Algorithm for `--emulate-ranks N`

Because stream cells (`src == 1`) represent only **0.1%–2%** of DEM cells (e.g., ~1–5M cells on 601M Middle Guadalupe; ~10–30M cells on 4B Tickfaw), we never partition the full raster into strips. Instead:

1. **Sparse stream-cell extraction (parallel/tiled):** Collect all cells with `src == 1` into a compact row-major array `StreamCell { x: u32, y: u32, dir: u8, elev: f32, ad8: f32, outlet_id: i32, next: u32 }` (~24 B/stream cell, with `next = u32::MAX` if downstream cell is not in the stream network). Also compute `contribs[u]` (count of upstream stream neighbors pointing to `u`) and exact `in_neighbors[u]` ordered by `m = 1..8`.
2. **Exact Pass 1 (`lengths`):** Reverse-topological walk on the sparse stream graph (from terminals upstream) computing `dist_to_outlet[u]` in `f32` using `dxdyc(y)` (`sqrt(dx^2 + dy^2)` for diagonals, `dx`/`dy` for cardinals, matching `streamnet.cpp:620-628`).
3. **Exact Pass 2 (`N`-rank wave emulation on the sparse graph):**
   - Partition `StreamCell` indices into `N` virtual row strips `row_bounds[0..=N]` using `linearpart.h:132-135`.
   - Maintain per virtual rank `r in 0..N`:
     - `que[r]: VecDeque<u32>` (cell FIFO)
     - `link_q[r]: VecDeque<u32>` (outbound boundary-crossing link indices)
     - `link_set[r]: Vec<u32>` (prepend-order LIFO list, stored as doubly-linked index links so `takeOut` is $O(1)$ instead of C++'s $O(L)$ scan)
     - `last_id[r]: i64 = -1` (next ID: `if last_id[r] == -1 { r } else { last_id[r] + N }`)
     - `top_touched[r]`, `bot_touched[r]`: bitsets/lists of columns `i` receiving a decrement on row `r_start` or `r_end - 1` during the current round.
   - **Round 0:** Scan each rank `r`'s stream cells in exact `(y, x)` row-major order; push every cell with `contribs == 0` to `que[r]`.
   - **Round loop (until all `que[r]` and `link_q[r]` are empty):**
     - For each rank `r in 0..N` (independent within a round — can even run in parallel across `r`!):
       - Drain `que[r]` in FIFO order, executing exact `streamnet.cpp:740-965` logic (`k == 0`, `k == 1`, `k > 1`, `mandatoryJunction`, `terminal`, 2-pass bubble sort on `nOrder`, `appendPoint` duplicate on terminal 1-cell links, `linkSetInsert` at head).
       - If downstream cell `next` is in the same rank `r`, decrement `contribs[next]` immediately and push to `que[r]` if `0`.
       - If `next` is in rank `r + 1` or `r - 1`, push the link to `link_q[r]` and record `(next_rank, next_x, is_top_row, delta_contribs)` in the round's border-exchange buffer.
     - **Round barrier (`streamnet.cpp:979-1049`):**
       - Step 1 (downward): For `r in 0..N-1`, pop links targeting `r + 1` from `link_q[r]` in FIFO order: `takeOut` from `link_set[r]`, prepend to `link_set[r + 1]`.
       - Step 2 (upward): For `r in 1..N`, pop remaining links targeting `r - 1` from `link_q[r]` in FIFO order: `takeOut` from `link_set[r]`, prepend to `link_set[r - 1]`.
       - Step 3 (`addBorders` + border enqueue): Apply recorded border `contribs` decrements. For each rank `r`, iterate touched columns `i` in **ascending `i` order (`0..TotalX`)**:
         - First, if `(i, r_start)` received a border decrement and now has `contribs == 0`, push `(i, r_start)` to `que[r]`.
         - Second, if `(i, r_end - 1)` received a border decrement and now has `contribs == 0` (and `r_end - 1 != r_start`, or as C++ checks `ny == 1` separately), push `(i, r_end - 1)` to `que[r]`.
   - **Final emission order:** Concatenate `link_set[0]` (head-to-tail), `link_set[1]` (head-to-tail), ..., `link_set[N-1]` (head-to-tail).
4. **Complexity:** $O(N_{\text{stream}})$ time, $O(N_{\text{stream}})$ memory — **<0.05 s on 76.8M cells, <0.2 s on 601M cells, <1.0 s on 4B cells** — with **100% bit-exact parity** to `mpiexec -n N streamnet` for every `N >= 1`!

---

### 2.2 Exact Catchment Polygon-Equivalence Specification

Verified empirically against `rasterio 1.5.0` (`GDALPolygonize`) + `shapely 2.1.2` + `geopandas 1.1.3` across 10 adversarial pinch/hole/bullseye topologies and 100 dense random multi-label grids (312 catchments, **0 mismatches at `tolerance=0.0`**).

#### Mask, Connectivity, and Coordinate Arithmetic
1. **Valid-cell mask (`delineate.py:255-263`):**
   - A pixel `(row, col)` is included iff `valid_dem[row, col] && labels[row, col] != MISSINGLONG && labels[row, col] >= 0`.
   - Cells outside this mask (DEM nodata, `MISSINGLONG = -2147483647`, negative labels) act as background (`None`) and are excluded from polygonization.
2. **Connectivity:** **`connectivity = 4`** (the default of `rasterio.features.shapes(source, mask=None, connectivity=4, transform=...)`). Two cells of label `L` sharing only a diagonal corner belong to **separate** polygons unless connected by a 4-adjacent path of `L` cells.
3. **Bit-exact vertex coordinates (0.0 ULP match to `GDALPolygonize`):**
   - Pixel `(row, col)` occupies grid square `[col, col + 1] × [row, row + 1]` in pixel-corner integer space.
   - Grid corner `(c, r)` maps to geographic `f64` coordinates using GDAL's exact left-to-right addition order (empirically verified to match `rasterio.features.shapes` to 0.0 ULP even on rotated affines, whereas `(c*gt[1] + r*gt[2]) + gt[0]` can differ by 1 ULP):
     ```rust
     let x = (gt[0] + (c as f64) * gt[1]) + (r as f64) * gt[2];
     let y = (gt[3] + (c as f64) * gt[4]) + (r as f64) * gt[5];
     ```
4. **Exact 4-connected boundary tracing + `dissolve` equivalence:**
   - **Mathematical theorem (verified empirically):** For any fixed catchment label `L`, distinct 4-connected components of `L` have disjoint interiors and zero shared 1-D boundary edges (they touch at most at isolated grid-corner points). Consequently, `geopandas.dissolve(by="terrain_stream_id")` (GEOS `unary_union`) produces:
     - A single **`Polygon`** if label `L` has 1 4-connected component.
     - A **`MultiPolygon`** of its $m$ component `Polygon`s if label `L` has $m \ge 2$ 4-connected components.
   - **Local $2 \times 2$ vertex rule (16-case LUT):** Orient every unit boundary edge with label `L` on the **left** in geographic coordinates (north-up: `WEST` on north edge of cell, `SOUTH` on west edge, `EAST` on south edge, `NORTH` on east edge). At every grid vertex `(c, r)` surrounded by cells `(NW, NE, SW, SE)`, the 4-bit mask `(NW==L, NE==L, SW==L, SE==L)` locally and uniquely determines edge pairing:
     - `0` or `4` bits: no edges.
     - `1` or `3` bits: single 90° corner vertex emitted.
     - `2` adjacent bits: straight wall, no corner emitted (collinear simplification).
     - `2` diagonal bits (**saddle vertex**): take the **left turn** (hugging label `L` tightly):
       - `NW==L && SE==L`: `EAST -> NORTH` and `WEST -> SOUTH` (both emit corner `(c, r)`).
       - `NE==L && SW==L`: `SOUTH -> EAST` and `NORTH -> WEST` (both emit corner `(c, r)`).
   - **Pinch-point splitting (`split_simple_rings`):** When two holes touch diagonally or a hole touches the exterior of the *same* 4-connected component at a saddle vertex, the left-turn walk creates a figure-8 cycle with a repeated vertex `(c, r)`. A linear-time stack pass splits any cycle at every repeated vertex into simple closed rings and strips any collinear junction vertex.
   - **Shell/hole classification & exact parent assignment:**
     - Compute exact integer shoelace twice-signed-area `area2 = sum(x_i * y_{i+1} - x_{i+1} * y_i)` in `(col, row)` coordinates: `area2 < 0` is an **exterior shell**, `area2 > 0` is an **interior hole**.
     - Sort shells of label `L` by `|area2|` ascending. For each hole ring, find its topmost `EAST`-going edge `(x1, y1) -> (x2, y1)` (minimum `y1`); cell `(y1, x1)` is guaranteed strictly inside the hole (and outside any island of `L` inside the hole). Test integer point `(x1 + 0.5, y1 + 0.5)` against shells via exact orthogonal vertical-edge ray-casting (with bbox prefilter); the first containing shell is the unique immediate parent shell.
     - Emit rings in OGC standard winding (CCW exterior, CW holes in geographic coordinates; flip if `gt[1]*gt[5] - gt[2]*gt[4] > 0` for south-up rasters).
   - **Area calculation:** Compute `area_sqmi` from exact polygon area in CRS linear units (or equivalently from exact integer cell count `cell_count * |det(gt)| * ft_per_unit^2 / 5280.0^2` — check: for orthogonal grid polygons, `Polygon.area == cell_count * |det(gt)|`, verify floating-point parity within `1e-12` relative or match Shapely's shoelace formula directly!).

#### Canonical Parity Verification Contract
For every `terrain_stream_id` (sorted ascending):
1. Set of `terrain_stream_id` values is identical.
2. For each ID: `shapely.normalize(rust_geom).equals_exact(shapely.normalize(legacy_geom), tolerance=0.0)` is `True` (exact vertex coordinates, ring counts, exterior/hole structure, and `Polygon` vs `MultiPolygon` type; invariant to ring start vertex, winding, and part order).
3. `rust_geom.is_valid` is `True`.
4. `downstream_terrain_stream_id`, `original_strahler_order`, `terrain_catchment_id`, `basin_id`, `edge_contaminated` match **identically**.
5. `area_sqmi` matches within `rtol=1e-12, atol=0.0` (or bit-exact when using identical shoelace / `cell_count * cell_area`).

---

### 2.3 Root-Cause Analysis: Why Larger `--max-memory` Caps Were Slower in Tiled Mode

In `bench/results/clb-t3-real-lidar-2026-11.md` (lines 141–148, 180), every single larger memory cap ran **5%–13% slower** (with <2% run-to-run variance) and sometimes overshot the memory cap:

| Terrain | Smaller Cap | Larger Cap | Wall Slowdown | Peak RSS Jump | Spill (Small → Large) |
|---|---|---|---|---|---|
| ELC (1.14B) | `2G` → 69.61 s | `4G` → 76.11 s | **+9.3%** | 2.11 → 4.69 GiB (+122%) | 0.10 → 0.00 GiB |
| Amite (1.28B) | `2G` → 92.68 s | `4G` → 97.51 s | **+5.2%** | 2.03 → 4.30 GiB (+112%) | 1.17 → 0.00 GiB |
| Tickfaw (3.99B) | `8G` → 201.41 s | `16G` → 227.40 s | **+12.9%** | 7.34 → 13.10 GiB (+78%) | 0.00 → 0.00 GiB |

#### Verified Root Cause (Code-Cited)

Tracing `pipeline_tiled::plan()` (`rust/src/pipeline_tiled.rs:164-250`) and `auto_tile_size()` (`rust/src/tiling/config.rs:152-158`) on all three terrains (6 threads, 4 outputs, 256×256 input blocks) shows a **3-for-3 exact step-change in tile size $T$**:

- **ELC & Amite at `2G`:** `auto_tile_size` starts at `2048` (`worker_bytes = 56 * 2050^2 + 2 MiB = 226.4 MiB`). `room * 0.4 / 226.4 MiB = 3 < 6` workers, so `plan()` halves $T$ to **`1024`** (`58.2 MiB/worker`, 6 workers, `cache = 1.0 GiB`).
- **ELC & Amite at `4G`:** `room * 0.4 / 226.4 MiB = 6 >= 6`, so `plan()` accepts **`T = 2048`** (4× tile area, `cache = 2.0 GiB`).
- **Tickfaw at `8G`:** `auto_tile_size(3.99e9, 8G)` = **`2048`** (`966` tiles, `cache = 4.0 GiB`).
- **Tickfaw at `16G`:** `auto_tile_size(3.99e9, 16G)` (`config.rs:153`: `budget >= 16 GiB && cells >= 5e8`) jumps to **`T = 4096`** (`253` tiles, `worker_bytes = 899 MiB × 6 = 5.4 GiB`, `cache = 8.0 GiB`).

Doubling $T$ (4× tile area) combined with an uncapped Tier-0 uncompressed cache triggers **five compounding penalties**:

1. **L3 cache & TLB cliff (`config.rs:152-158`, `pipeline_tiled.rs:222-246`):** On CLB-t3 (i9-11900, 16 MiB shared L3 across 6 cores ≈ 2.7 MiB/core), a `T = 1024` tile's hot working arrays (`dir` 1 MiB, `labels` 2 MiB, `fel` 4 MiB, `levels` 4 MiB) stay cache-friendly during random-access Priority-Flood, flat BFS, and AreaD8 topological walks. At `T = 2048` (40–58 MiB/worker) and `T = 4096` (160–226 MiB/worker), random accesses miss L3 and TLB on every hop, saturating DRAM bandwidth across 6 workers.
2. **Pass C work amplification & unconditional full-tile scans (`d8_tiled.rs:1244-1353, 1500-1509`):** A 4× larger tile pulls 4× as many cells (including steep non-flat cells) into `d8.dir`, `d8.elev`, `d8.adj`, and `d8.levels` (11 B/cell) whenever any single flat touches its perimeter. On every border-relaxation round, `relax_tile()` decompresses, mutates, re-compresses, and runs `core_max(&frame, &fall, &rise)` (`d8_tiled.rs:1500-1509`) over the **entire** `T×T` tile (scanning 128 MiB at `T=4096` even when 50 cells changed).
3. **Tier-0 uncompressed `Vec` churn & kernel `mmap`/`munmap` storms (`pipeline_tiled.rs:456, 462`, `d8_tiled.rs:658-665, 804-815`, `store.rs:389-416`):** Both `PitRemovePlan::keep_raw()` and `StoreOptions::default()` insert tiles into `Tier::Ram` (uncompressed). At `T = 2048..4096`, each tile `Vec` is 16–64 MiB — above glibc's `MMAP_THRESHOLD` — so every `take()` / `put_owned()` / eviction triggers kernel `mmap()` anonymous zero-page faults and cross-core `munmap()` TLB shootdowns. Additionally, `d8_tiled.rs:804-815` steals scratch `Vec`s (`std::mem::take`) into the cache instead of copying/compressing, forcing fresh multi-MiB allocations on every deferred tile, while concurrent workers in `transition()` hold raw + compressed buffers simultaneously — explaining why `4G` runs overshot to **4.69 GiB** (ELC) and **4.30 GiB** (Amite).
4. **OS/ZFS page-cache displacement:** Holding 4.7–13.1 GiB of uncompressed Tier-0 tiles in process RSS evicts the OS/ZFS ARC cache during 1.8–4.4 GiB GeoTIFF writes (ELC `2G` with 0.10 GiB spill beat `4G` with 0 spill by 6.5 s).
5. **Straggler tail imbalance at `T = 4096`:** Tickfaw at `T = 4096` has only 253 tiles across 6 workers with 42.9% unevenly clustered coastal flats, making end-of-pass straggler tails 4× longer and creating bursty 256-block output flushes into `AsyncTileWriter`.

Concrete fixes are scoped in **WP-D7**.

---

## 3. Work Packages

### WP-D1: Threshold + Single-Pass Dual AreaD8 (Unchecked & Checked)

**Goal:** Port TauDEM `Threshold` (`Threshold.cpp`) with exact parity, and upgrade `AreaD8` (in-memory and tiled) so a single accumulation pass produces **both** unchecked (`-nc`) contributing area and the exact edge-contamination bitmask (avoiding running AreaD8 twice as `fim-commander` currently does).

- **Files / Modules:**
  - New: `rust/src/threshold.rs` (in-memory & tiled threshold kernel)
  - Modified: `rust/src/area.rs`, `rust/src/area_tiled.rs`, `rust/src/main.rs` (`threshold` subcommand, `--dual-edge` / `--edge-out` support in `aread8` and `pipeline`), `rust/src/lib.rs`
- **Algorithm & Data Structures:**
  - **Threshold (`Threshold.cpp:114-130`):**
    - Inputs: `ssa: &[f32]` (nodata `f32`), `thresh: f32` (default `100.0`, parsed as `f32` to match C++ `sscanf("%f")`), optional `mask: &[i16]` (`-mask`).
    - Output: `src: Vec<i16>` (`SHORT_TYPE`, nodata `i16::MIN = -32768`):
      - If `ssa` is nodata -> `-32768`.
      - Else without mask -> `if ssa >= thresh { 1 } else { 0 }`.
      - Else with mask -> `if ssa >= thresh && mask >= 0 { 1 } else { 0 }` (matching C++ `Threshold.cpp:118`: `mask` is compared `>= 0` directly without `isNodata` check).
    - Also provide an in-process fused `BitVec` / `u8` stream-mask helper (`threshold_mask`) for `delineate` so `StreamNet` never has to round-trip an `i16` GeoTIFF unless requested.
  - **Single-Pass Dual AreaD8 (`aread8.cpp` + `area.rs`):**
    - **Key observation:** In `aread8.cpp`, edge contamination is purely **monotone boolean reachability**: a valid cell `u` is edge-contaminated (`checked_ad8[u] == MISSINGFLOAT`) iff `u` itself has any out-of-bounds or nodata 8-neighbor, OR any upstream cell draining into `u` is edge-contaminated. Importantly, **contamination never changes the unchecked accumulation value** of any cell!
    - In `area.rs`: Run the existing parallel topological-order accumulation once, carrying a 1-bit `contaminated` flag per cell (packed in a `Vec<u64>` bitset = **0.125 B/cell**, or stored in the unused MSB of the `indeg: Vec<u8>` array during accumulation for **0 B/cell extra RAM**! `indeg` only uses bits `0..=3` for values `0..=8`; bit 7 = `EDGE_CONTAMINATED`!).
    - Initialization: For every valid cell with a valid D8 code, check its 8 neighbors (already inspected during indegree counting!). If any 8-neighbor is out-of-bounds or has `dir == DIRECTION_NODATA`, set bit 7 (`EDGE_CONTAMINATED`).
    - Propagation: When draining cell `u` into `v`, propagate `area[v] += area[u]` (unchecked) AND `indeg[v] |= (indeg[u] & EDGE_CONTAMINATED)`.
    - **Dual-mode semantics for `fim-commander` (`delineate.py:104-120`):**
      - When `edge_contamination_check = True` (default): `fim-commander` runs `aread8` checked (twice in legacy C++!) — so `Threshold`, `StreamNet`, and `flow_accumulation_sqmi.tif` consume **`ad8_checked = if contaminated(u) { AREA_NODATA } else { unchecked_area[u] }`**, while `edge_contamination.tif` / QA consume `contaminated(u)`.
      - When `edge_contamination_check = False` (`--no-edge-check`): `fim-commander` runs `aread8 -nc` for accumulation/threshold/streamnet AND runs checked `aread8` for edge flags — so `Threshold`, `StreamNet`, and `flow_accumulation_sqmi.tif` consume **`unchecked_area[u]`**, while `edge_contamination.tif` / `subcatchments.edge_contaminated` / `qa.json` STILL consume `contaminated(u)`!
      - Single-pass Dual AreaD8 produces both `(unchecked_area, contaminated_bit)` in **one** pass, eliminating the redundant second `aread8` run in BOTH configurations!
    - **Edge raster output** (for `fim-commander`): `1.0f32` if `valid_dem && contaminated`, `0.0f32` if `valid_dem && !contaminated`, `-9999.0f32` if `!valid_dem`.
    - **Note on `-o` (outlets) / `-wg` (weights):** Preserve existing standalone `aread8` support; dual mode works identically with weights (`weight` nodata also poisons bit 7) and without outlets.
- **Memory per Cell:**
  - In-memory Dual AreaD8: **0 B/cell extra** over existing `area.rs` (bit 7 of `indeg: Vec<u8>`), plus optional `0.125 B/cell` packed bitset retained for downstream `StreamNet` / `delineate` QA.
  - In-memory Threshold: **2 B/cell** (`Vec<i16>`) only when standalone `threshold` writes `src.tif`; **0.125 B/cell** (1-bit mask) when fused inside `delineate`.
- **Tiled / Streaming Design:**
  - **Dual AreaD8 tiled (`area_tiled.rs`):** Pass 1 ALREADY computes per-tile perimeter transfer `(exit_node, local_area, local_contaminated)` and already runs `poisoned_nodes` propagation on the perimeter graph! Currently `AreaOptions.edge_check` chooses *either* checked or unchecked. Add `EdgeMode::Dual` that always accumulates unchecked `local_area` (never zeroing out `area` on contamination) while *simultaneously* propagating `poisoned: bool` through the exact same perimeter graph and tile Pass 2! Pass 2 yields `(area_unchecked: &[f32], edge_bits: &[u8])` per tile in one sweep — cutting AreaD8 runtime in half for `fim-commander`.
  - **Threshold tiled:** Stateless single-pass per-tile map (`f32 -> i16`, 0 cross-tile state), directly fusible into AreaD8 Pass 2 (and into `StreamNet` Pass 1 stream-cell extraction).
- **Parity Tests:**
  - `TauDEM-Test-Data/ReferenceResult/Base/`: `logansrc.tif`, `logansrc1.tif`, `logansrc2.tif` (with and without `-mask`), `Geographic/enogeosrc*.tif`.
  - Dual AreaD8 bit-exact identity against two separate runs (`aread8` checked + `aread8 -nc` unchecked) on Logan, Spring Creek, RAS 7.0, and Muncie (both in-memory and tiled).
  - Verify edge cases: 1-cell border, interior nodata island poisoning downstream, cycles (already handled in `area.rs`), `ad8 > 2^24` f32 replay parity.
- **Effort Estimate:** **S (1.5–2 agent-days)**.

---

### WP-D2: Pure-Rust `StreamNet` Port (Exact Parity + `--emulate-ranks N` + Pure-Rust Shapefile)

**Goal:** Complete pure-Rust port of `streamnet.cpp` + `linklib.h`, reproducing `-ord`, `-w`, `-tree`, `-coord`, and `-net` (`.shp/.shx/.dbf/.prj`) with exact parity to C++ TauDEM for any emulated MPI rank count `N`.

- **Files / Modules:**
  - New: `rust/src/streamnet.rs` (sparse stream graph, Pass 1 lengths, Pass 2 exact `N`-rank emulation, Pass 3 parallel watershed labeling `-w`, `ord` emission, `tree.dat` / `coord.dat` formatters, `reachshape` attribute engine)
  - New: `rust/src/shapefile.rs` (thin pure-Rust ESRI Shapefile `.shp`/`.shx`/`.dbf`/`.prj` writer for 2D PolyLine with exact TauDEM 17-field DBF widths & decimal precision — or upstream small width/precision override into `terrio::drivers::vector::shapefile`)
  - Modified: `rust/src/main.rs` (`streamnet` subcommand), `rust/src/lib.rs`, `rust/src/io.rs` (I16/I32 writers for `ord` / `w`)
- **Algorithm & Data Structures:**
  - **CLI Flags (`streamnetmn.cpp` parity + extension):**
    - `-fel`, `-p`, `-ad8`, `-src`, `-ord`, `-tree`, `-coord`, `-net`, `-w`, optional `-o` (outlets shapefile/GeoJSON/GeoParquet via `terrio`), optional `-sw` (single watershed value `1`), optional `-netlyr` (ignored for `.shp`), **new `--emulate-ranks N`** (default `1` for standalone `streamnet` unless specified; `delineate` exposes `--emulate-ranks N` defaulting to `8` for `fim-commander` compatibility).
  - **Compact Sparse Stream Graph (for $S$ stream cells where `src == 1`, typically $S \le 0.02 N_{\text{cells}}$):**
    - `StreamNode` (28 B): `x: u32, y: u32, elev: f32, ad8: f32, length: f32, next: u32, order: i16, dir: u8, flags: u8` (`MANDATORY_JUNCTION`, `TERMINAL`, etc.), plus `outlet_id: i32` (stored in a sparse `HashMap<u32, i32>` only if `-o` is supplied).
    - `in_head` / `in_neighbors`: compact CSR or fixed `[u32; 8]` (only for cells with `contribs > 0`, sorted in `m = 1..8` neighbor order).
    - Grid-to-stream index lookup: in-memory uses `HashMap<u64, u32>` or flat sparse row-index `row_ptr: Vec<u32>` + binary search on `x` (4 B/row + 0 B/non-stream cell!). Row-pointer + binary search on `x` uses **0 B/non-stream cell** and resolves `(x, y)` in <15 ns.
  - **Pass 1 (`lengths`):** Reverse-topological walk on `StreamNode`s:
    - Terminal stream cells (`next == NONE`): `length = 0.0f32`.
    - Non-terminal stream cell `u` draining to `v` in direction `dir`: `step = dxdyc_step(y, dir) as f32` (`dx` for E/W, `dy` for N/S, `sqrt(dx^2+dy^2)` for diagonals — verify exact `f64`/`f32` cast order in `streamnet.cpp:620-628`); `length[u] = length[v] + step`.
  - **Pass 2 (`--emulate-ranks N` exact wave simulation):** Exact algorithm from §2.1. Preserves all C++ quirks verified from `streamnet.cpp`:
    - 1-cell terminal links (`k == 0` terminal non-mandatory, `k == 0` mandatory junction, `k > 1` terminal) duplicate their point (`numCoords == 2`, `streamnet.cpp:784, 799-801, 920-924`).
    - At `k > 1` junctions (`streamnet.cpp:839-862`): 2-pass bubble sort with strict `>` on `nOrder` (stable on ties); highest two become `u1, u2`; remaining `k-3..0` merge sequentially creating `k-1` links total; `order = if ord1 == ord2 { ord1 + 1 } else { max(ord1, ord2) }`, `magnitude = mag1 + mag2`.
    - At `mandatoryJunction`: `wsGrid` stores the ending link's `Id` (`u1`), while `idGrid` stores the continuing link's `Id` (`streamnet.cpp:794`).
    - `Link` stores: `id: i32, ds_link: i32, us_link1: i32, us_link2: i32, order: i32, magnitude: i32, shape_id: i32, coords: Vec<StreamCoord>` (where `StreamCoord { x: f64, y: f64, dist: f32, elev: f32, area: f32 }` with exact `tiffIO::globalXYToGeo` (`tiffIO.cpp:593-597`): `geoX = (xleftedge + dlon / 2.0) + (globalX as f64) * dlon`, `geoY = (ytopedge - dlat / 2.0) - (globalY as f64) * dlat`).
  - **Pass 3 (Parallel Watershed Labeling `-w` & `-ord`):**
    - **`ord` raster (`i16`, nodata `-32768`):** Every off-stream cell is `0i16` (even DEM nodata cells, matching `streamnet.cpp:1461-1468`); every stream cell is `order as i16`.
    - **`w` raster (`i32`, nodata `MISSINGLONG = -2147483647`):** Initialize stream cells to their `wsGrid` value (or `1` if `-sw`), off-stream cells to `UNSET`.
      - **In-memory algorithm (parallel path-compression / reverse-BFS):** Instead of C++'s iterative MPI frontier, use parallel multi-pass pointer jumping OR reverse-DFS/BFS from stream cells (or top-down path tracing with atomic memoization on `Vec<AtomicI32>`): each thread scans rows, traces downstream along `p` until hitting any labeled cell (either a stream cell or an already-labeled cell, or a boundary/nodata/cycle sentinel `NO_STREAM = -2147483647`), then back-fills the traced chain with that label! Amortized **1 visit per cell**, lock-free, **100% deterministic**, 4 B/cell (`Vec<i32>`).
  - **Exact `tree.dat` & `coord.dat` Formatting (`streamnet.cpp:1164-1180`, `linklib.h:836`):**
    - `tree.dat`: one line per link in final `linkSet[0..N]` order:
      `"\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n"` (`Id`, `startCoord`, `endCoord`, `dsLink`, `usLink1`, `usLink2`, `order`, `shapeId`, `magnitude`; 0-based inclusive `startCoord..=endCoord`).
    - `coord.dat`: for each link in final order, for each coordinate in upstream-to-downstream order:
      `"\t{:.6}\t{:.6}\t{:.6}\t{:.6}\t{:.6}\n"` (`geoX`, `geoY`, `distToOutlet`, `elev`, `ad8 * cellarea` where `cellarea = dxA * dyA` computed in `f64` then stored in `f32`).
  - **Exact `streams.shp` Attributes (`reachshape`, `streamnet.cpp:163-360`, verified against `logannet1.shp` & `logannet1.dbf`):**
    - Shape type: **2D PolyLine (type `3`)** (verified in `logannet1.shp` binary header!).
    - Vertex order: **Reversed** relative to `coord.dat` — **index 0 is the downstream outlet**, index `np - 1` is the upstream start! (`fim-commander` relies on `item.coords[0]` being the outlet!).
    - Critical verified formula for **`DSContArea`** (`streamnet.cpp:291-297`): tracks `dslast` — the area of the **second-to-last** distinct point (just upstream of the downstream confluence cell), NOT `area[np - 1]`! (Verified on `logannet1.dbf` record 0: `8877600.0` vs junction cell `21206700.0`).
    - `Length` & `StraightL`: projected = `sqrt(dx^2 + dy^2)` in `f64`; geographic = `geotoLength` in `f64`.
    - `strmDrop = elev[0] - elev[np - 1]`; `Slope = if length > 0.0 { drop / length } else { 0.0 }`; `USContArea = area[0]`; `DOUTEND = lengthd[np - 1]`; `DOUTSTART = lengthd[0]`; `DOUTMID = (DOUTEND + DOUTSTART) * 0.5f32`.
    - **All 17 DBF fields (verified against `streamnet.cpp:163-240` and binary header of `logannet1.dbf`):**
      `LINKNO` (N 6.0), `DSLINKNO` (N 6.0), `USLINKNO1` (N 6.0), `USLINKNO2` (N 6.0), `DSNODEID` (N 12.0), `strmOrder` (N 6.0), `Length` (N 16.1), `Magnitude` (N 6.0), `DSContArea` (N 16.1), `strmDrop` (N 16.2), `Slope` (N 16.12), `StraightL` (N 16.1), `USContArea` (N 16.1), `WSNO` (N 6.0), `DOUTEND` (N 16.1), `DOUTSTART` (N 6.1), `DOUTMID` (N 6.1).
    - **Shapefile crate choice:** `terrio::drivers::vector::shapefile` already writes `.shp/.shx/.dbf/.prj`, **except** `dbf_fields` (`shapefile.rs:1498-1526`) hardcodes widths (`Integer` -> 9/18, `Float` -> 24.15) ignoring `FieldDef.width`/`precision`. Two clean options:
      - **Recommended:** Write a tiny (~220-LOC) dedicated pure-Rust 2D PolyLine Shapefile writer in `rust/src/shapefile.rs` (zero extra crate dependencies; writes exact `.shp` type 3, `.shx`, `.dbf` with exact 17-field widths/decimals and exact rounding so `geopandas.read_file("streams.shp")` matches C++ TauDEM's `.dbf` to the last decimal digit, and `.prj` copied from `terrio`'s WKT1 CRS). Optionally also submit a 15-line PR to `terrio` to honor explicit `FieldDef.width`/`precision`.
      - **Important for `streams.geoparquet` parity:** When `delineate` writes `streams.geoparquet` directly without going through `streams.shp`, round the 8 float columns (`Length`, `DSContArea`, `StraightL`, `USContArea`, `DOUTEND`, `DOUTSTART`, `DOUTMID` to 1 decimal; `strmDrop` to 2; `Slope` to 12) **or** confirm whether `fim-commander` prefers full precision vs DBF-rounded parity. Recommend matching DBF rounding in `--compat-dbf-rounding` (or matching legacy C++ parity tests within `1e-1` on `.1`-rounded DBF fields, and exact full-precision float64 in direct GeoParquet with documented tolerance).
- **Memory per Cell:**
  - In-memory standalone `streamnet`: `p` (1 B) + `w` (4 B) + `ord` (2 B, or streamed directly during write = 0 B!) + `StreamNode`s (~0.3–0.6 B/DEM-cell amortized) ≈ **5.5–6 B/cell** (note `fel`, `ad8`, `src` are only read once during sparse stream-cell extraction and dropped immediately!).
  - In-memory fused `delineate`: `p` (1 B) is already resident; adds `w` (4 B) + sparse stream graph (~0.5 B/cell).
- **Tiled / Streaming Design:** Detailed in WP-D7 (Pass 1 sparse extraction per tile -> in-RAM `N`-rank solve on sparse graph -> Pass 2 tiled `w` propagation via a D8 perimeter exit-label graph analogous to `area_tiled.rs`).
- **Parity Tests:**
  - `TauDEM-Test-Data/ReferenceResult/streamnet_data/`: `loganord3.tif`, `loganw.tif`, `logantree.dat`, `logancoord.dat`, `logannet1.{shp,shx,dbf,prj}` (verify exact `N` used to generate reference, and run C++ `mpiexec -n {1,2,4,8} streamnet` on Logan, EnoGeo geographic, Spring Creek, and adversarial synthetic grids with `k=3,4,5` confluences, mandatory `-o` junctions, 1-cell headwater-terminal links, and streams crossing strip boundaries multiple times up & down!).
- **Effort Estimate:** **L (4–5 agent-days)**.

---

### WP-D3: Pure-Rust Catchment Polygonization, GeoParquet Writers & Edge QA

**Goal:** Eliminate Python `rasterio.features.shapes()`, `geopandas.dissolve()`, and `delineation_edge_qa` full-grid raster masks by implementing streaming 4-connected polygonization + dissolve, pure-Rust GeoParquet emission (`subcatchments`, `streams`, `outlets`), and streaming `all_touched` AOI QA counts in `taudem-fast`.

- **Files / Modules:**
  - Modified: `rust/Cargo.toml` (enable `parquet` feature on `terrio`: `features = ["geotiff", "parquet"]` — pure Rust, zero C deps)
  - New: `rust/src/polygonize.rs` (4-connected left-turn 16-case LUT boundary tracer, `split_simple_rings`, exact integer hole-to-shell assignment, both scanline in-memory and tiled seam-stitching streaming)
  - New: `rust/src/geoparquet.rs` (writers for `streams.geoparquet`, `subcatchments.geoparquet`, `outlets.geoparquet` via `terrio::drivers::vector::geoparquet` with exact `fim-commander` column names, Arrow types, and CRS metadata)
  - New: `rust/src/qa.rs` (streaming `all_touched` polygon rasterization for `parent_mesh` / `subject_area` GeoParquet/GeoJSON/Shapefile inputs, computing exact `delineation_edge_qa` metrics and writing `qa.json`)
- **Algorithm & Data Structures:**
  - **Catchment Polygonization (`polygonize.rs`, spec from §2.2):**
    - **Scanline Frontier Engine (works both in-memory and per-tile!):**
      - Sweeps rows `r = 0..=H` keeping only `prev_row` and `curr_row` (masked `w` labels: `i32`, `-1` for background/nodata; memory = $8 W$ bytes = 340 KB even at $W = 42,810$).
      - At each vertex `(c, r)`, evaluates the 16-entry LUT for each distinct valid label in `{NW, NE, SW, SE}` (at most 4 labels).
      - Maintains active open chains on the horizontal frontier (`frontier[c]`, indexed by column `c` for vertical edges crossing row `r`, plus current horizontal active chain across the row):
        - Straight vertical/horizontal continuations extend the chain endpoint without allocating a vertex (only 90° corners are appended!).
        - Concave/convex corners append `(c: u32, r: u32)` (8 bytes/corner!).
        - Saddle vertices (2 diagonal bits) deterministically apply the 4-connected left-turn pairing.
        - When two ends of the same open chain meet, the ring closes immediately -> push to `rings_by_label[label]`.
      - **Simultaneous per-catchment accumulation:** In the exact same scanline pass over `(w, edge_bits)`, accumulate for every `label`:
        - `cell_count: u64` (for exact area cross-check)
        - `edge_contaminated: bool` (`|= edge_bits[row, col]`, reproducing PR #677's single-pass `np.unique(labels[label_mask & edge])`!)
      - **Per-catchment assembly (embarrassingly parallel over `terrain_stream_id`):**
        - Run `split_simple_rings` on every closed ring of label `L`.
        - Classify by exact integer `area2` (`< 0` shell, `> 0` hole), sort shells by `|area2|` ascending, assign every hole via topmost-east interior point `(x1 + 0.5, y1 + 0.5)` + bbox-filtered orthogonal ray-casting.
        - Convert `(c, r)` to `(x, y)` via GDAL's exact `(gt[0] + c * gt[1]) + r * gt[2]` formula.
        - Build `Polygon` (if 1 shell) or `MultiPolygon` (if $\ge 2$ shells), sort rows ascending by `terrain_stream_id`.
    - **Memory footprint:** For 601M Middle Guadalupe (~10,109 catchments, ~8M total corner vertices), all corners across all catchments take **~64 MiB**! Even at 4B Tickfaw (~50,000 catchments, ~40M corners), all corners take **~320 MiB** (and in tiled mode, completed tile-interior rings can be flushed to `TileCache`/spill if needed).
  - **GeoParquet Emission (`geoparquet.rs` via `terrio` `parquet` feature):**
    - Verified in `terrio`'s `geoparquet.rs:1330-1370`:
      - Emits GeoParquet 1.1 with WKB `geometry`, `geometry_bbox` covering struct, Snappy compression, `ARROW:schema`, and PROJJSON CRS metadata derived from the input raster's CRS.
      - **Critical `terrio` type rule (`geoparquet.rs:1361`):** `FieldType::Integer` becomes `Int64` iff `FieldDef.width >= 10` (otherwise `Int32`). Always set `width = 18` on `terrain_stream_id`, `downstream_terrain_stream_id`, `original_strahler_order`, `USLINKNO1`, `USLINKNO2`, `DSNODEID`, `Magnitude`, `WSNO` so `geopandas.read_parquet` receives exact `int64` dtypes matching `delineate.py:250-251`!
    - **Exact Schemas (verified against `delineate.py:228-295, 453-455`):**
      1. **`streams.geoparquet`** (row order = `StreamNet` output order, matching `streams.shp`):
         `terrain_stream_id` (`Int64`), `downstream_terrain_stream_id` (`Int64`), `USLINKNO1` (`Int64`), `USLINKNO2` (`Int64`), `DSNODEID` (`Int64`), `original_strahler_order` (`Int64`), `Length` (`Float64`), `Magnitude` (`Int64`), `DSContArea` (`Float64`), `strmDrop` (`Float64`), `Slope` (`Float64`), `StraightL` (`Float64`), `USContArea` (`Float64`), `WSNO` (`Int64`), `DOUTEND` (`Float64`), `DOUTSTART` (`Float64`), `DOUTMID` (`Float64`), `geometry` (`LineString`, outlet at coord 0).
      2. **`subcatchments.geoparquet`** (sorted ascending by `terrain_stream_id`):
         `terrain_stream_id` (`Int64`), `geometry` (`Polygon` / `MultiPolygon`), `downstream_terrain_stream_id` (`Int64`), `original_strahler_order` (`Int64`), `terrain_catchment_id` (`Utf8`: `"link-{id}"`), `basin_id` (`Utf8`: `"{id}"`), `area_sqmi` (`Float64`: `area_crs * ft_per_unit^2 / 5280.0^2`), `edge_contaminated` (`Bool`).
         - Note on `ft_per_unit`: read linear unit factor from raster CRS via `terrio` (`1.0` for US Survey Foot / International Foot — match `delineate.py:194-205` exact `crs.linear_units_factor` = `meters_per_unit / 0.3048`, verify US Survey Foot vs International Foot `0.3048006096012192 / 0.3048 = 1.000002`!).
      3. **`outlets.geoparquet`** (row order = `streams.geoparquet`):
         `terrain_stream_id` (`Int64`), `downstream_terrain_stream_id` (`Int64`), `original_strahler_order` (`Int64`), `geometry` (`Point` = `streams.geometry.coords[0]`), `basin_id` (`Utf8`), `terrain_catchment_id` (`Utf8`).
  - **Edge QA & `all_touched` AOI Rasterization (`qa.rs`):**
    - **`whole_grid` QA counts** (`valid_dem_cells`, `edge_contaminated_cells`, `nodata_cells`): accumulated for free (3 `u64` counters!) during Dual AreaD8 / AreaDinf!
    - **`parent_mesh` / `subject_area` AOI QA counts (`delineate.py:312-406`):**
      - **Design decision — Rust streaming AOI vs Python:**
        - **Option A (Recommended for WP-D3):** Support `--parent-domain <path>` and `--subject-area <path>` (GeoParquet/GeoJSON/Shapefile, already projected to DEM CRS or reprojected via `terrio::reproject_layer`). Reuse GDAL 3.13's exact `all_touched` scanline + Bresenham/DDA edge-burn algorithm (already ported in `terrio::ops::rasterize`!) executed **per tile or per row strip** (never allocating a full-grid `bool` mask!). Each tile rasterizes only the polygons whose bbox intersects the tile into a tiny `T×T` bitmask (128 KiB at `T=1024`), then ANDs with `valid_dem` and `edge_bits` to accumulate `{cells, valid_dem_cells, nodata_cells, edge_contaminated_cells}` and union `aoi = parent | subject`.
        - **Fallback / boundary with Python (WP-D8):** If `parent_domain` / `subject_area` requires exotic CRS datum shifts not yet covered by `terrio::reproject_layer`, `fim-commander` (which already holds those tiny polygons in memory — typically 1–10 polygons!) simply reprojects them to `dem.crs` via `pyproj`/`geopandas` in <5 ms and writes a tiny temp GeoParquet/GeoJSON in DEM CRS to pass to `--parent-domain` / `--subject-area`! That gives **zero-RAM streaming QA at 4B cells** AND **100% pyproj CRS-reprojection parity** with zero risk!
- **Memory per Cell:**
  - In-memory: **~0.1–0.2 B/cell** (corners + row frontier; does not copy `w`).
  - Tiled/streaming: **O(tile perimeter + catchment corners)** (~64 MiB at 601M cells, ~320 MiB at 4B cells).
- **Parity Tests:**
  - All 10 adversarial pinch/hole/bullseye grids + 100 random multi-label grids (rotated & north-up affines) verified with `shapely.normalize(a).equals_exact(shapely.normalize(b), 0.0)`.
  - Logan, Spring Creek, Upper Guadalupe: full comparison of `subcatchments.geoparquet`, `streams.geoparquet`, `outlets.geoparquet`, and `qa.json` (including `parent_mesh` and `subject_area` `all_touched` cell counts) against `fim-commander`'s legacy Python `read_taudem_outputs` + `delineation_edge_qa` + `write_delineation_artifacts`.
  - Verify `geopandas.read_parquet()` reads all 3 Rust-written GeoParquet files with exact CRS equality (`gdf.crs == raster.crs`) and exact pandas/pyarrow dtypes.
- **Effort Estimate:** **L (4–5 agent-days)**.

---

### WP-D4: Cloud Optimized GeoTIFF (COG) Output via `terrio`

**Goal:** Write the 4 canonical float32 COGs (`filled_dem.tif`, `flow_direction.tif`, `flow_accumulation_sqmi.tif`, `edge_contamination.tif`) directly from `taudem-fast` using `terrio`, matching `rasterio`'s `driver="COG"` output contract (`delineate.py:430-452`).

- **Verified `rasterio` COG Defaults (`rasterio 1.5.2` / GDAL 3.12.2):**
  - `dtype = float32`, `nodata = -9999.0`, `count = 1`, `AREA_OR_POINT = Area`
  - `TILED = YES`, block size `512 × 512`, `COMPRESS = LZW` (no predictor default, or `PREDICTOR=YES` — GDAL COG default is `LZW` with `PREDICTOR=NO` unless specified, and `fim-commander` passes no extra creation options!)
  - `LAYOUT = COG` (GDAL ghost structural metadata, IFDs before data, smallest overview first)
  - Power-of-2 overviews down to $\le 512$ px using GDAL `OVERVIEW_RESAMPLING = CUBIC` (default for continuous float32 in GDAL COG driver; `fim-commander` does not override it)
  - `BIGTIFF = IF_SAFER` (auto-upgrades >4 GiB outputs like 4B-cell Tickfaw).
- **Verified `terrio` Capability (`terrio` `997b3a8`, `crates/terrio/src/drivers/gtiff_write.rs:4783-5588`):**
  - `terrio` **ALREADY** has a bounded-memory streaming `CogWriter` behind `GeoTiffWriter::create(path, header, options)` when `options.driver = Some(RasterDriver::Cog)`!
  - `CogWriter` streams full rows from top to bottom (`write_rows_slice`), compresses 512-row tile bands in parallel into per-level temporary spool files (`ChunkSpool`), computes exact GDAL-3.13 overviews on the fly using a sliding row window, and in `finish()` lays out the COG IFDs followed by smallest-to-largest overview spools (byte-for-byte identical to whole-raster COG).
  - **Gap discovered in `terrio`:** `CogWriter` only accepts **sequential top-to-bottom row bands** (`write_rows_slice`), NOT out-of-order `write_compressed_tile` (`gtiff_write.rs:3894, 3974, 3989`).
- **Files / Modules:**
  - New: `rust/src/cog.rs` (COG writer wrapper around `terrio::GeoTiffWriter` with `RasterDriver::Cog`, `float32`, `nodata = -9999.0`, `512×512` tiles, `LZW`, `BIGTIFF=IF_SAFER`, plus a **RowBandAssembler** adapter for tiled streaming passes)
  - Modified: `rust/src/io.rs`, `rust/src/tiling/writer.rs` (optional row-band streaming mode for COG sinks)
- **In-Memory vs Tiled/Streaming COG Design:**
  - **In-Memory Mode:** Stream 512-row bands directly from the in-memory raster arrays (`fel`, `p`/`ang`, `ad8`/`sca`, `edge`) into `terrio::GeoTiffWriter` (COG mode) with on-the-fly conversion (`p: u8 -> f32`, `ad8 -> sqmi f32`, `edge_bit -> {0.0, 1.0, -9999.0}`), **never allocating a second full float32 grid**!
    - Memory overhead per active COG writer: ~`4 * 512 * width * 4` bytes (including overview sliding windows & `COG_IN_FLIGHT=3` buffers) ≈ 220 MiB for $W = 27,477$ (601M) or 350 MiB for $W = 42,810$ (4B) when written sequentially one COG at a time (or ~80 MiB if `COG_IN_FLIGHT` is bounded).
  - **Tiled / Streaming Mode (solving the sequential-row constraint cleanly):**
    - Notice that in tiled `delineate`, passes emit tiles in arbitrary/reverse order (`EmitOrder::Reverse` in Pass B, arbitrary completion in Pass C, reverse in Pass E).
    - **Two clean strategies (recommend Strategy 1 as primary, Strategy 2 for ultra-tight RAM):**
      - **Strategy 1 — Tile-Row-Band Sequential Emission / Streaming COG Pass:**
        - **For `filled_dem` (Pass B) and `flow_accumulation_sqmi` + `edge_contamination` (Pass E):** Simply schedule tiles **row-band by row-band** (top `ty = 0` to bottom `ty = tiles_y - 1`, parallel across `tx` within each tile-row band!) whenever COG output is enabled! Each tile-row band has height `T` (e.g., `1024`, an exact multiple of COG tile height `512`!), so as soon as all `tiles_x` tiles in row-band `ty` finish, assemble the `T × width` float32 band (or two `512 × width` bands: `512 * 42810 * 4 = 83 MiB`!) and push straight to `CogWriter::write_rows_slice`! **Zero extra disk I/O, zero intermediate GeoTIFFs!**
        - Note: Pass B currently runs in `EmitOrder::Reverse` to get Tier-0 RAM hits from Pass A. With WP-D7's compressed Tier-1 cache (which fits nearly all compressed tiles in RAM anyway), top-down row-band order costs <1% CPU while eliminating an entire 4B-cell read+write pass for `filled_dem.tif`!
        - **For `flow_direction.tif` (D8/Dinf):** Pass B finishes interior tiles and Pass C finishes border-flat tiles, so directions are complete only after Pass C (and are already cached in `TileCache` `pipeline.p` for Pass D!). At the start of Pass D (which ALREADY sweeps tiles top-to-bottom!), stream `pipeline.p` tile-row by tile-row into `CogWriter` for `flow_direction.tif` — again **zero extra disk reads**!
      - **Strategy 2 — Spool/Scratch Budget Awareness:** `CogWriter` writes compressed tile spools to `spool_dir(path)` (same directory as the output file) during `write_rows_slice` and copies them in `finish()`. Document temp disk headroom requirement (~1× final compressed COG size temporarily during write; cleaned up immediately on `finish()`). Also ensure `CogWriter` calls `finish()` sequentially per COG (not all 4 `CogWriter`s open simultaneously on ultra-tight budgets if `4 × row_band_ram` exceeds budget; write `filled_dem` in Pass B, `flow_direction` in Pass D, and `flow_accumulation_sqmi` + `edge_contamination` in Pass E — at most 2 `CogWriter`s open concurrently!).
- **Memory per Cell:** **O(width × 512)** per open COG writer (constant in height: ~84 MiB raw band + ~150 MiB overview/compress buffers at $W = 42,810$, independent of $H$).
- **Parity Tests:**
  - Validate every emitted COG with `terrio`'s built-in `validate_cog` AND GDAL/Python `validate_cloud_optimized_geotiff` / `rasterio.open` checks:
    - `driver == "GTiff"`, `LAYOUT == "COG"`, `dtype == "float32"`, `nodata == -9999.0`, `block_shapes == [(512, 512)]`, `compression == Compression.lzw`, `overviews(1)` non-empty power-of-2 sequence matching GDAL COG.
    - Full-resolution pixel values: **bit-exact** (max diff `0.0`, mask delta `0`) against `fim-commander`'s `write_delineation_artifacts` COGs on Logan, Spring Creek, and Upper Guadalupe.
    - Overview pixel values: match GDAL COG `CUBIC` overviews within `terrio`'s verified GDAL 3.13 parity tolerance.
- **Effort Estimate:** **S–M (2–3 agent-days)**.

---

### WP-D5: Fused `taudem-fast delineate` Subcommand (End-to-End Orchestrator)

**Goal:** Provide a single fused subcommand `taudem-fast delineate` that reads the input DEM **once** and writes every product needed by `fim-commander` (and optional TauDEM native diagnostics) in one process, in either `--mode in-memory`, `--mode tiled`, or `--mode auto`, with structured timing/memory/QA receipts.

- **Files / Modules:**
  - New: `rust/src/delineate.rs` (in-memory fused orchestrator)
  - New: `rust/src/delineate_tiled.rs` (tiled streaming fused orchestrator extending `pipeline_tiled.rs`)
  - Modified: `rust/src/main.rs` (`delineate` CLI parser and dispatch), `rust/src/profile.rs` (per-stage counters & receipt JSON)
- **CLI Design:**
  ```text
  taudem-fast delineate \
    -z <input_dem.tif> \
    --out-dir <dir> \
    --stream-area-sqmi <f64>              # or --stream-threshold-cells <f32> (mutually exclusive)
    [--flow-direction-method d8|dinfinity] # default: d8
    [--emulate-ranks <N>]                  # default: 8 (matches fim-commander mpi_ranks)
    [--no-edge-check]                      # uses unchecked (-nc) accumulation for flow_accumulation_sqmi/threshold/streamnet and marks qa_status unverified, while STILL computing edge_contamination.tif & subcatchment edge flags from checked pass (exact delineate.py:104-120 parity)
    [--parent-domain <path>]               # optional polygon vector for AOI edge QA
    [--subject-area <path>]                # optional polygon vector for AOI edge QA
    [--write-native-rasters]               # also write stream_mask.tif, catchment_labels.tif, original_strahler_order.tif (required for fim-commander HUC8 clip!)
    [--write-taudem-vectors]               # also write stream_tree.dat, stream_coordinates.dat, streams.shp
    [--four-way]                           # PitRemove -4
    [--mode auto|in-memory|tiled]          # default: auto
    [--max-memory <size>]                  # e.g. 4G, 8G, 16G
    [--tile-size <N>]
    [--scratch-dir <dir>]
    [--threads <N>]                        # overrides RAYON_NUM_THREADS
    [--profile-json <path>]
    [--receipt-json <path>]                # structured machine-readable summary (artifact paths, checksums/counts, qa summary, mode, peak RSS, wall timings)
  ```
- **Threshold Conversion Formula (exact parity with `delineate.py:105, 128`):**
  - `fim-commander` computes `cell_area_sqft = (dx * ft_per_unit) * (dy * ft_per_unit)` and `threshold = stream_area_sqmi * 5280^2 / cell_area_sqft` (float64, NOT rounded to integer!), formatted as `format(threshold, ".17g")` and parsed by TauDEM `Thresholdmn.cpp` as `f32` (`sscanf("%f")`). Supporting `--stream-threshold-cells <f32>` directly lets `fim-commander` pass the exact threshold with zero ambiguity, while `--stream-area-sqmi` computes `(stream_area_sqmi * 27_878_400.0 / cell_area_sqft) as f32` for standalone CLI runs.
- **Native Raster Retention for HUC8 Clip (PR #680 Compatibility):**
  - Audited PR #680 (`huc8_clip.py`): it clips **6 rasters**: `filled_dem.tif`, `flow_direction.tif`, `flow_accumulation_sqmi.tif`, `edge_contamination.tif`, `stream_mask.tif`, and `catchment_labels.tif`!
  - Therefore `--write-native-rasters` emits `stream_mask.tif` (`i16`, nodata `-32768`), `catchment_labels.tif` (`i32`, nodata `-2147483647`), and `original_strahler_order.tif` (`i16`, nodata `-32768`) as tiled DEFLATE GeoTIFFs alongside the 4 COGs with minimal overhead (<2% wall time, streamed during the same pass).
- **In-Memory vs Tiled `--mode auto` Selection:**
  - In-memory peak bytes estimate for `delineate`:
    - `d8`: `~11.5 B/cell` (`fel` 4 B dropped after D8, `p` 1 B, `ad8` 4 B, `w` 4 B, plus peak transient scratch ~2.5 B/cell; staged lifetime keeps peak ≤ 11.5 B/cell!).
    - `dinfinity`: `~16 B/cell` (must keep D8 `p` + `w` for StreamNet + Dinf `ang` 4 B + `sca` 4 B, or release D8 buffers before running Dinf from `fel` -> **peak stays ≤ 12.5 B/cell**!).
  - Switch to `Tiled` automatically when `estimated_peak > 0.80 * memory_budget` or `cells > u32::MAX`.
- **Stage Lifetime & Peak-Memory Minimization (In-Memory):**
  1. Read DEM -> PitRemove -> stream `filled_dem.tif` COG.
  2. D8FlowDir -> drop `fel` (unless `dinfinity` requested, in which case run DinfFlowDir now, stream `flow_direction.tif` COG, then drop `fel`!). If `d8`, stream `flow_direction.tif` COG from `p`.
  3. Dual AreaD8 -> if `d8`, stream `flow_accumulation_sqmi.tif` and `edge_contamination.tif` COGs.
  4. Threshold + StreamNet sparse extraction -> drop `ad8` (and `fel` if still held for `streamnet`? Note: `StreamNet` only needs `fel` at **stream cells** — extract `stream_elev` in step 2 or before dropping `fel`! Wait: stream cells aren't known until step 4! So either keep `fel` until step 4 extraction (+4 B/cell) OR drop `fel` after writing `filled_dem.tif` and read `fel` only at the 1% stream cells? Actually, keeping `fel` until step 4 takes `4 B (fel) + 1 B (p) + 4 B (ad8) = 9 B/cell` — **before** `w` (4 B) is allocated! Then extract sparse stream nodes (reading `fel` & `ad8`), **drop `fel` AND `ad8`** immediately -> RSS drops to `1 B (p) + 0.5 B (stream graph)` -> THEN allocate `w` (4 B/cell) -> peak is STILL **only ~9.5 B/cell**!!).
  5. StreamNet Pass 3 (`w`) -> drop `p` -> run Polygonize + GeoParquet (`subcatchments`, `streams`, `outlets`) + QA (`qa.json`) -> drop `w`.
  - **Result:** Full end-to-end in-memory `delineate` peaks at **~9.5–10.5 B/cell** (virtually identical to Phase 1's 9.1 B/cell)!
- **Parity & Integration Tests:**
  - End-to-end `taudem-fast delineate` (`--mode in-memory` vs `--mode tiled`) producing bit-exact rasters, canonical-exact polygons, and identical `qa.json` on Logan, Spring Creek, and Upper Guadalupe.
- **Effort Estimate:** **M (2.5–3 agent-days)**.

---

### WP-D6: D-Infinity (`DinfFlowDir` + Dual `AreaDinf`)

**Goal:** Pure-Rust ports of `dinf.cpp` (`dinfflowdir`) and `areadinf.cpp` (`areadinf`, with single-pass dual unchecked+checked accumulation) with exact parity to C++ TauDEM, enabling `flow_direction_method = "dinfinity"` in `fim-commander` without C++/MPI.

- **Files / Modules:**
  - New: `rust/src/dinf.rs` (in-memory `dinfflowdir` steep pass + BFS flat resolution + `SET2` facet router)
  - New: `rust/src/areadinf.rs` (in-memory `areadinf` single-pass dual unchecked+checked topological DAG accumulation)
  - Modified: `rust/src/main.rs` (`dinfflowdir` and `areadinf` standalone subcommands), `rust/src/lib.rs`, `rust/src/delineate.rs`
- **Critical Verification: Does D8's $O(N_{\text{flat}})$ BFS-Equivalence Trick Apply to `dinf.cpp`?**
  - **YES — 100% verified line-by-line against `G:\GH\TauDEM\src\dinf.cpp:598-833`!**
  - **Three exact subtleties that must be preserved verbatim for bit-exact parity:**
    1. **`dontCross` on float angles (`dinf.cpp:65-100, 664-725`):** `incfall` calls `dontCross(k, i, j, flowDir)` where `flowDir` is `f32` radians in `[0, 2π)`, comparing `flowDir == 2.0f / 4.0f / 6.0f / 8.0f`! Although `8.0f > 2π` is impossible, exact float hits at `2.0f, 4.0f, 6.0f` radians are possible in theory; include the exact check in `incfall` for strict parity (zero cost: 1 branch on flat diagonals).
    2. **Unresolvable pits & `incrise` (`dinf.cpp:701-779`):** Identical to D8: stalled `incfall` marks remaining unreached cells `flowDir = MISSINGFLOAT (-FLT_MAX)` while keeping them in `que` so `incrise` still runs over them with identical multi-source unweighted BFS formula (`s = last_rise + 2 - d`, verified in `dinf.cpp:747-779`, where the final termination pass still executes lines 762–768 adding `+1`).
    3. **8-Facet `SET2` flat router (`dinf.cpp:375-528`):** Unlike D8's `setFlow2`, `SET2` evaluates all 8 triangular facets `(K = 1..8)` using `dn > 0` (reached by `incrise`) vs `dn == 0` across four branch cases per facet, plus a C++ quirk at lines `415-426, 464-470`: even after `diagOutFound` sets `KD = K`, later facets `K' > K` with `SK[K'] > SMAX` (`0.0`) overwrite `KD` because `SMAX` stays `0.0`. Port `SET2` and `VSLOPE` verbatim in `f64` using TauDEM's exact `PI = 3.14159265359` (`commonLib.h:76`).
  - **Multi-pass `artificial`:** Just like `d8.rs`, track `Narrow(u16)` / `Wide(u32)` levels (avoiding C++'s `int16_t` overflow on giant flats while matching bit-for-bit on all non-overflowing flats) and overwrite working `elev` with `(elev2) as f32` if `totalStillFlat > 0`.
  - **Expected Speedup:** C++ `dinfflowdir` has the exact same $O(N \cdot D_{\text{flat}})$ iterative flat bottleneck as C++ `d8flowdir` — Rust's level-synchronous parallel BFS gives the same **100×–1,000× speedup**!
- **`AreaDinf` Algorithm (`areadinf.cpp`, `commonLib.cpp:76-91`):**
  - **Proportional split (`prop(angle: f32, k: i32, dx: f64, dy: f64)`):** Precompute per-row `aref[10]` from `atan2(dy, dx)` and `PI = 3.14159265359`. Each valid cell with angle `ang >= 0` sends flow to **at most 2** adjacent neighbors with weights `p1, p2` (`p < 1e-5` ignored, returning `-1.0`).
  - **Exact local seed (`areadinf.cpp:212-213`):** Unweighted initial contribution is `dx_c` (projected cell width in CRS linear units, NOT `1.0`!). Output is Specific Catchment Area (`sca: f32`, nodata `-1.0f32`).
  - **Dual single-pass accumulation:** Identical trick and `edge_contamination_check` contract (`delineate.py:164-165`) to WP-D1! Pack `indeg` (`0..=8`) in bits `0..=3` and `EDGE_CONTAMINATED` in bit `7` of `Vec<u8>`. Each valid cell checks all 8 neighbors for out-of-bounds/nodata to initialize bit `7`, then propagates `sca[v] += p * sca[u]` (unchecked) AND `indeg[v] |= indeg[u] & EDGE_CONTAMINATED` in parallel Kahn's topological-order waves. When `edge_contamination_check = True`, `flow_accumulation_sqmi.tif` uses `sca_checked` (nodata where bit 7 is set); when `False`, it uses `sca_unchecked`, while `edge_contamination.tif`, `subcatchments.edge_contaminated`, and `qa.json` always use bit 7!
  - **Floating-point summation order:** Because Dinf cells can have up to 8 upstream neighbors contributing fractional `f32` areas, to achieve exact/near-exact parity with C++ `areadinf.cpp` (which sums upstream contributions in fixed `k = 1..8` neighbor order as each cell pops when `indeg == 0`), pull from the 8 incoming neighbors in fixed `k = 1..8` order when cell `v` becomes ready (`indeg == 0`) instead of race-order atomic adds! That makes parallel `areadinf` **100% deterministic AND bit-exact with C++ `areadinf.cpp`**!
- **Memory per Cell:**
  - `dinfflowdir`: `fel` (4 B) + `ang` (4 B) + `slp` (4 B, streamed out) + flat scratch (`12 B` only on flat cells) ≈ **9–12 B/cell** (drops `slp` via row-streaming just like `sd8` -> **8.5 B/cell**!).
  - `areadinf`: `ang` (4 B) + `sca` (4 B) + `indeg+edge` (1 B) + active wave queues (~0.5 B) ≈ **9.5 B/cell**.
- **Tiled / Streaming Design:** Detailed in WP-D7.
- **Parity Tests:**
  - `TauDEM-Test-Data/ReferenceResult/Base/`: `loganang.tif`, `loganslp.tif`, `logansca.tif`, `loganscanf.tif`, `loganscao.tif`, `demDoubleang.tif`, `demDoublesca.tif`, `topo3fel1ang.tif`, `topo3fel1sca.tif`.
  - `TauDEM-Test-Data/ReferenceResult/AreaDinf/`: `logansca_1..9.tif` (weighted, outlets, `-nc` vs checked).
  - `TauDEM-Test-Data/ReferenceResult/Geographic/`: `enogeoang.tif`, `enogeoslp.tif`, `enogeosca.tif`, `enogeoscao.tif`.
  - Real LiDAR: Spring Creek (`dinfflowdir` + `areadinf` checked & `-nc` vs C++).
- **Effort Estimate:** **M–L (3.5–4.5 agent-days)**.

---

### WP-D7: Tiled / Streaming Architecture for D1–D3 & D6 + Memory-Cap Slowdown Fix

**Goal:** (1) Fix the verified tiled memory-cap slowdown anomaly (§2.3) so larger `--max-memory` is monotonically faster (or equal) and never overshoots its RSS cap; (2) Implement bounded-memory tiled streaming engines for `StreamNet` (WP-D2), `Polygonize` (WP-D3), `DinfFlowDir` + `AreaDinf` (WP-D6), and `Delineate` (WP-D5), scaling cleanly to $4\times 10^9+$ cells under 4–16 GiB RAM.

- **Files / Modules:**
  - Modified: `rust/src/tiling/config.rs`, `rust/src/tiling/store.rs`, `rust/src/pipeline_tiled.rs`, `rust/src/d8_tiled.rs`, `rust/src/area_tiled.rs`
  - New: `rust/src/streamnet_tiled.rs`, `rust/src/polygonize_tiled.rs`, `rust/src/dinf_tiled.rs`, `rust/src/areadinf_tiled.rs`, `rust/src/delineate_tiled.rs`

#### Part A: Fixing the Tiled Memory-Cap Slowdown (§2.3)
1. **Fix `auto_tile_size` (`config.rs:152-158`) and `plan()` (`pipeline_tiled.rs:222-246`):**
   - Change automatic tile side target to **`1024`** up to `2e9` cells, and cap auto tile size at **`2048`** (never auto-select `4096` unless explicit `--tile-size 4096` or perimeter graph bytes alone would exceed 15% of `budget`, i.e., $>10^{10}$ cells).
   - **Decouple tile size from `--max-memory`:** Extra memory budget goes into **larger compressed TileCache** (eliminating spill) and **full worker count**, never inflating tiles past the L3-optimal sweet spot (`1024`–`2048`).
2. **Add a bounded Tier-0 RAM ceiling (`max_raw_bytes`) in `TileCache` (`store.rs`):**
   - Split `CacheConfig` into `budget_bytes` (total Tier-0 + Tier-1 RAM) and `max_raw_bytes` (default `min(256 MiB, budget_bytes / 4)`), AND set `StoreOptions { initial: Tier::Compressed, .. }` for cold cross-pass layers (`d8.elev`, `d8.adj`, `d8.levels`, `pipeline.p`).
   - Result: Eliminates multi-16/64 MiB `mmap`/`munmap` anonymous page-fault churn and prevents RSS from displacing the OS/ZFS page cache, while fitting 4–10× more tiles in Tier-1 LZ4 RAM (zero spill at 4G/8G/16G).
3. **Eliminate scratch-stealing & full-tile `core_max` scans in `d8_tiled.rs`:**
   - Replace `layers.dir.put_owned(id, std::mem::take(&mut s.dirs))` (`d8_tiled.rs:804-815`) with `put(id, &s.dirs)` directly into `Tier::Compressed`, keeping worker scratch `Vec`s permanently allocated and warm!
   - In `relax_tile()` (`d8_tiled.rs:1332`): store each deferred tile's tight **deferred-cell bounding box** `[min_x..=max_x, min_y..=max_y]` (or sparse deferred cell index list when `<10%` of tile is deferred) so `core_max` scans only deferred cells rather than all $T^2$ cells!
4. **Tighter RSS accounting in `plan()`:** Include transient compression + `CogWriter` row-band memory in `reserve_bytes`/`writer_bytes` so Peak RSS stays $\le 1.05 \times$ `--max-memory` (fixing the 4.69 GiB / 4.30 GiB overshoot at `4G`).
5. **Acceptance Gate:** Re-run ELC (`2G`, `4G`), Amite (`2G`, `4G`), and Tickfaw (`8G`, `16G`):
   - `wall(4G) <= wall(2G)` and `wall(16G) <= wall(8G)` (within 1% noise).
   - ELC `4G` drops from 76.11 s to **~65–68 s**; Tickfaw `16G` drops from 227.4 s to **~185–195 s**; Peak RSS $\le 4.1$ GiB on `4G`.

#### Part B: Tiled Streaming Designs for New Stages
1. **Tiled `StreamNet` (`streamnet_tiled.rs`):**
   - **Pass S1 (Sparse extraction, fused into Dual AreaD8 Pass 2 / Threshold!):** As each tile finishes `ad8`, scan cells with `ad8 >= thresh` (stream cells) and emit `StreamNode` records `(x, y, dir, elev, ad8)` into a global compact `Vec<StreamNode>` (using the `fel` halo already in `TileCache` or reading only stream tiles). Wait: to avoid keeping `fel` in `TileCache` across Passes B→E, notice two clean options:
     - **Option 1 (Zero extra cache pressure, recommended):** StreamNet only needs `fel` at the **0.1%–2% stream cells**! After Pass E emits `ad8` and extracts `(x, y, dir, ad8)` for all stream cells (~10M cells on 4B Tickfaw, sorted by `(tile_y, tile_x)`), sample `fel` at just those stream cells from the already-written `filled_dem.tif` COG (reading only tiles that contain stream cells — or keeping a tiny compressed `fel` copy in `TileCache` if budget allows!). Reading ~100–500 tiles from OS page-cached `filled_dem.tif` takes **<0.5 s** and saves keeping 4–16 GiB of `fel` in `TileCache` across Passes C–E!
   - **Global Sparse Solve (in RAM, <1 s):** Run Pass 1 (`lengths`) + Pass 2 (`--emulate-ranks N` wave simulation) on `Vec<StreamNode>`. Produces `LinkTable` and a sparse per-tile map `tile_stream_labels[tile_id]: Vec<(u32, i32, i16)>` (`(local_idx, ws_id, strahler_order)`).
   - **Pass S2 (Tiled Watershed Labeling `-w`, exact D8 perimeter exit-label graph — analogous to `area_tiled.rs`!):**
     - **Sub-pass S2a (per tile, parallel):** Read tile's `p` from `TileCache` (`pipeline.p`), seed stream cells with `ws_id`. Trace every off-stream cell downstream inside the tile until hitting either (i) a local stream cell (final `ws_id` known immediately!), (ii) nodata/boundary/cycle (`MISSINGLONG`), or (iii) a tile perimeter exit cell `e` (record local tag `EXIT(e)`). Also record for every perimeter entry cell `p_in` which local stream `ws_id` or exit `e` it reaches!
     - **Global Perimeter Label Solve (in RAM, <0.05 s):** Same compact perimeter graph as `area_tiled.rs` (`~20 B/perimeter cell`, ~40 MiB at 4B cells!). Every perimeter cell has out-degree $\le 1$; one linear pointer-chase resolves every perimeter exit `e` to its final global `ws_id` (`i32`, or `MISSINGLONG`).
     - **Sub-pass S2b (per tile, parallel, row-band order):** Replace each `EXIT(e)` tag with `global_label[e]`, immediately yielding the final `w: [i32; T*T]` tile! Directly feed `w` into:
       - optional `catchment_labels.tif` writer,
       - **Tiled Polygonize (Pass P1)** (zero `w` storage in `TileCache` needed — just a 1-cell `BorderTable<i32>` of tile perimeters = ~16 MiB at 4B cells!).
2. **Tiled `Polygonize` (`polygonize_tiled.rs`):**
   - **Because the 4-connected left-turn 16-case LUT (§2.2) is 100% local to each $2 \times 2$ cell window**, polygonization tiles **without any multi-round relaxation**!
   - **Pass P1 (per tile, parallel, fused into StreamNet Sub-pass S2b!):**
     - Each tile `(tx, ty)` owns vertices `(c, r)` for `c in x0..x1` (`..=W` on rightmost tiles) and `r in y0..y1` (`..=H` on bottom tiles), using its `w` core + 1-cell North/West halo from `BorderTable<i32>` (Wait: if S2b runs top-to-bottom row-band by row-band, we only need `BorderTable<i32>` populated for the 1-cell south/east strips — or run S2b in two tiny lines: populate `BorderTable<i32>` during S2a/S2b, since every perimeter cell's `w` label is ALREADY known from the global perimeter solve BEFORE S2b even starts!!).
     - **GENIUS SIMPLIFICATION:** Every tile perimeter cell's final `w` label IS ALREADY KNOWN from the Global Perimeter Label Solve! So S2b ALREADY has the exact 1-cell halo of `w` labels for every tile in **one single parallel pass**!
     - Inside tile `(tx, ty)`: run the scanline frontier tracer over the tile.
       - Rings that close completely inside the tile emit immediately to `closed_rings[label]` (already corner-simplified!).
       - Open boundary chains that hit a tile seam `(c_seam, r_seam)` record a compact `SeamChain { label: i32, start_v: (u32, u32), start_dir: u8, end_v: (u32, u32), end_dir: u8, corners: Vec<(u32, u32)> }`.
     - Accumulate per-label `cell_count` and `edge_contaminated` in the same pass.
   - **Pass P2 (Global Seam Stitch + Assembly, parallel over `label`):**
     - Group `SeamChain`s by `label`. Stitch chains where `chain_a.end_v == chain_b.start_v && chain_a.end_dir == chain_b.start_dir` (exact $O(1)$ hash lookup on `(v, dir)` — each seam vertex/dir has unique degree 1 per label because saddle pairing already happened locally at vertex creation!), removing any collinear seam corner where `chain_a` and `chain_b` continue in the same direction!
     - Run `split_simple_rings`, integer shell/hole assignment, GDAL affine transform, and emit `subcatchments.geoparquet`.
   - **Memory at 4B cells:** `BorderTable<i32>` (~16 MiB) + all corners (~320 MiB) + seam chains (~20 MiB) ≈ **~360 MiB peak**, completely independent of raster cell count!
3. **Tiled `DinfFlowDir` (`dinf_tiled.rs`):**
   - Exact structural twin of `d8_tiled.rs`!
   - Pass B: Steep 8-facet `VSLOPE` per tile (note: `dinf` has NO `dontCross` in the steep pass, so **`SteepSchedule::Wavefront` is NEVER needed** — always 100% parallel!). Classify interior vs border-touching flats, solve interior flats immediately via `incfall` + `incrise` + `SET2` BFS.
   - Pass C: Identical `BorderTable<f32>` (`ang`, `elev`) + `BorderTable<u32>` (`fall`, `rise`) label-correcting relaxation rounds across deferred border-flat tiles, followed by `SET2` routing!
4. **Tiled `AreaDinf` (`areadinf_tiled.rs`, dual unchecked + checked):**
   - **Key difference from D8:** In D-infinity, flow from a single tile perimeter entry cell `p` can split across **multiple** perimeter exit cells $q_1, q_2, \dots, q_k$ with fractional weights $w(p \to q_j) \in (0, 1]$ summing to $\le 1$.
   - **Memory-bounded design (Two-Pass Iterative Tile-DAG / Sparse Perimeter Transfer vs Direct Sweep):**
     - **Important risk analysis:** If a tile has $P = 4T \approx 4,096$ perimeter cells, a naive dense transfer matrix would be $P^2$, which is unacceptable. However, in D-infinity terrain, how many distinct exit cells does one perimeter entry cell actually reach? On real terrain, flow converges into channels (usually 1–4 exits), EXCEPT on wide convex ridges/planar slopes where flow can fan out across dozens of exits.
     - **Bounded-memory algorithm (Exact Tile-Sweep Topological DAG Relaxation — ZERO $O(P^2)$ transfer matrix!):**
       - **Why it works & stays $O(P)$ memory:** Keep ONLY a `BorderTable<f64>` (or `f32`) of **inflow areas** crossing each tile seam + `BorderTable<u8>` of **inflow contamination bits** (`~24 B/perimeter cell` = ~50 MiB at 4B cells!) plus a tiny tile-dependency graph (each tile records the bitmask of its 8 neighbor tiles that receive flow from it, 1 byte/tile!).
       - **Pass 1 (Initial local accumulation + tile-DAG discovery, parallel):** Every tile computes its internal Dinf accumulation from local `dx_c` seeds (zero inflow from outside) and records its outward boundary flow into `BorderTable` + which neighbors receive flow + whether any internal cell touches an incoming border edge with non-zero flow (marking downstream tiles `dirty`).
       - **Pass 2 (Incremental delta propagation rounds on `dirty` tiles, topological wave order):**
         - Instead of building an entry-to-exit matrix, when a tile receives new inflow delta $\Delta A > 0$ (or new contamination bit) along its perimeter from upstream tiles, run **linear superposition** on JUST the affected sub-DAG inside the tile (pushing only cells with $\Delta A > 0$ through a local priority/topological queue — because Dinf accumulation is strictly linear: $\text{SCA}(A_0 + \Delta A) = \text{SCA}(A_0) + \text{SCA}_{\text{zero-seed}}(\Delta A)$!).
         - Wait: to guarantee **bit-exact** `f32` summation order (avoiding tiny rounding drift from splitting $A_0 + \Delta A$) AND minimize tile reloads:
           - First, check if the **tile-level dependency graph is a DAG** (true on ~95%+ of tiles; only tiles with mutually crossing ridge/valley meanders form small SCCs of 2–4 tiles!).
           - On DAG tiles: once all upstream tiles feeding tile `t` have finalized their outgoing border values, tile `t` runs **EXACTLY ONCE** in topological order (reading its final exact border inflows, computing exact `sca` in fixed `k = 1..8` order, writing `sca` directly to the output sink, and releasing its `ang` tile immediately!).
           - On small cyclic tile SCCs (tiles whose meanders cross back and forth across a seam): run exact perimeter-inflow delta rounds (usually 2–4 rounds, bounded by meander cross count!) storing only `BorderTable` inflows (never an $O(P^2)$ matrix!), then one final exact `k = 1..8` Pass 2 write!
       - **Result:** Memory is strictly **$O(\text{perimeter cells})$ (~50 MiB at 4B cells)** — NEVER quadratic — and every non-SCC tile is loaded **only twice** (Pass 1 DAG discovery + Pass 2 final write), achieving bit-exact parity with in-memory `areadinf`!
- **Parity Tests:**
  - Every tiled stage (`streamnet_tiled`, `polygonize_tiled`, `dinf_tiled`, `areadinf_tiled`, `delineate_tiled`) must match its in-memory counterpart **bit-for-bit** on rasters (`max_diff = 0, mask_delta = 0`), **canonical-exact** (`tolerance = 0.0`) on catchment polygons, and **identically** on `tree.dat`, `coord.dat`, `streams.shp`, GeoParquet attributes, and `qa.json` — tested at small adversarial tile sizes (`--tile-size 16`, `32`, `64`, `128`, `256`) on Logan, EnoGeo, Spring Creek, and multi-catchment synthetic grids with seams slicing across pinch points, holes, confluences, and flat lakes!
- **Effort Estimate:** **XL (6–8 agent-days total: ~1.5d slowdown fix + ~2d tiled StreamNet/Polygonize + ~2.5–3.5d tiled Dinf/AreaDinf + ~1d tiled Delineate integration)**.

---

### WP-D8: `fim-commander` Integration, Parity Campaign & Python Boundary

**Goal:** Wire `taudem-fast delineate` into `fim-commander` as a full end-to-end engine option, retain full compatibility with receipts, HUC8 clipping (PR #680), and downstream ROG stages (`rog-conflate`, `rog-rank`, `rog-carve`), and run a formal parity campaign against retained C++ runs.

- **Files / Modules (in `fim-commander` repo — implemented in a separate PR against `fim-commander` after WP-D1..D7 land):**
  - Modified: `src/fim_commander/methods/rog/schemas.py`, `src/fim_commander/methods/rog/delineate.py`, `src/fim_commander/methods/rog/stages.py`, `src/fim_commander/methods/rog/contracts.py`, `docker/taudem/Dockerfile` / `scripts/build_taudem_rs_image.sh`, `tests/test_rog_delineate.py`, `docs/artifact-contracts.md`
- **Engine Selection & Schema:**
  - Extend `d8_engine` (or introduce `delineate_engine` while preserving backward-compatible `d8_engine` enum):
    - `"taudem-cpp"`: legacy full C++/MPI + Python normalization.
    - `"taudem-rs"`: existing PR #676 hybrid (Rust D8 steps + C++/MPI Threshold/StreamNet + Python normalization).
    - `"taudem-rs-full"` (recommended name; or `"taudem-fast-full"`): single `taudem-fast delineate` invocation replacing ALL TauDEM MPI binaries AND Python `read_taudem_outputs` / `delineation_edge_qa` / `write_delineation_artifacts`!
  - Require `d8_max_memory_mib` (or `max_memory_mib`) when `taudem-rs-full` is selected, forwarded as `--max-memory <N>M`.
  - Pass `--emulate-ranks <mpi_ranks>` (default `8`), `--stream-threshold-cells <computed>`, `--flow-direction-method <d8|dinfinity>`, `--write-native-rasters` (for HUC8 clip compatibility), `--profile-json`, `--receipt-json`.
- **What Stays in Python (Explicit Boundary):**
  1. **Request validation & input pre-flight (`delineate.py:60-85`):** Schema validation, terrain spacing/CRS checks, threshold cell count calculation.
  2. **Optional stream burning (`burn_depth_ft > 0`):** Still runs prior to delineation if requested (currently unsupported/not yet enabled in `execute_taudem` either; keep outside `taudem-fast`).
  3. **AOI polygon CRS projection & coverage check (tiny polygons, <5 ms):** Reproject `parent_domain` and `subject_area` to DEM CRS via `geopandas.to_crs`, validate `is_valid` and `raster_extent.covers`, write tiny temp GeoJSON/GeoParquet in DEM CRS for `taudem-fast delineate --parent-domain ... --subject-area ...`.
  4. **Stage-level halo clipping & ras2cng review assembly (`stages.py:294-335`):** Renaming full-halo GeoParquets to `terrain_halo_*.geoparquet`, clipping vectors to `model_domain` union (`clipped_to_model_domain = True`), optional HUC8 raster/vector clipping (`huc8_clip.py`, which reads the 4 COGs + `stream_mask.tif` + `catchment_labels.tif`), writing stage manifest/receipts, and invoking `ras2cng` review assembly.
  - **Everything expensive is 100% in Rust:** zero Python raster loads (no `rasterio.open(...).read()` of 600M–4B cell arrays!), zero `rasterio.features.shapes()`, zero `geopandas.dissolve()`, zero full-grid `geometry_mask()`, zero Python COG re-encoding!
- **Parity Campaign Plan (Against Retained C++ Units + Synthetic Suite):**
  1. **Synthetic & Unit Suite (CI, <10 s):**
     - `TauDEM-Test-Data` Logan (projected) & EnoGeo (geographic) at `N = 1, 4, 8`.
     - Synthetic pinch/hole/island-in-hole/bullseye catchment test suite (`test_rog_delineate.py`).
     - Synthetic `d8` and `dinfinity` tests with `parent_domain` + `subject_area` (verifying `all_touched` QA counts, `qa_status` pass/unverified, `halo_edge_contaminated_cells`).
  2. **Real LiDAR Parity Units (CLB-t3 / Slurm):**
     - **Spring Creek (55.5M cells):** Full `taudem-cpp` vs `taudem-rs-full` (both `d8` and `dinfinity`, `N=8`, in-memory and tiled).
     - **Upper Guadalupe (76.8M cells):** Full parity against retained C++ run (all 4 COGs bit-exact on full res, `streams`/`subcatchments`/`outlets` GeoParquet canonical-exact, `qa.json` identical; measure full-stage wall time target **<12 s** vs 153.6 s C++ / 119.6 s PR #676!).
     - **Middle Guadalupe (601.3M cells, 10,109 catchments):** Full parity against retained C++ run (measure wall time target **<55 s** vs >1,400 s C++!).
     - **Tickfaw WS1 (3.99B cells, tiled `--max-memory 8G`):** Stress benchmark & self-parity (`8G` vs `16G`, confirming monotonic speed and bounded RSS).
- **Effort Estimate:** **M (2–3 agent-days)**.

---

## 4. Dependency Graph & Parallelization Schedule

```
                     ┌──────────────────────────────┐
                     │ WP-D1: Threshold + Dual Ad8  │ (1.5-2d)
                     └──────────┬─────────┬─────────┘
                                │         │
               ┌────────────────▼───┐   ┌─▼────────────────────────┐
               │ WP-D2: StreamNet   │   │ WP-D4: terrio COG Output │ (2-3d, independent!)
               │ (N-rank + .shp)    │   └─────────────┬────────────┘
               │ (4-5d)             │                 │
               └────────┬───────────┘                 │
                        │                             │
               ┌────────▼───────────┐   ┌─────────────┴────────────┐
               │ WP-D3: Polygonize  │   │ WP-D6: DinfFlowDir +     │ (3.5-4.5d, independent!)
               │ + GeoParquet + QA  │   │ Dual AreaDinf            │
               │ (4-5d)             │   └─────────────┬────────────┘
               └────────┬───────────┘                 │
                        │                             │
                        ▼                             ▼
               ┌──────────────────────────────────────────────────┐
               │ WP-D5: Fused `taudem-fast delineate` (in-memory)   │ (2.5-3d)
               └────────────────────────┬─────────────────────────┘
                                        │
        ┌───────────────────────────────┴───────────────────────────────┐
        │                                                               │
        ▼                                                               ▼
┌───────────────────────────────────────────────┐    ┌────────────────────────────────┐
│ WP-D7: Tiled D1-D3 & D6 + Memory-Cap Fix      │    │ WP-D8a: fim-commander in-mem   │
│ (Part A slowdown fix can start IMMEDIATELY!)  │    │ integration & 76M/601M parity  │
│ (6-8d total; Part A = 1.5d parallel w/ D1!)   │    │ (2-3d; finalized after WP-D7)  │
└───────────────────────┬───────────────────────┘    └────────────────────────────────┘
                        │
                        ▼
               ┌────────────────────────────────┐
               │ WP-D8b: Full tiled integration │
               │ & 4B Tickfaw verification      │
               └────────────────────────────────┘
```

### Parallelization Waves (Maximum Concurrency)

| Wave | Parallelizable WPs | Wall Time (with 3–4 concurrent agents) | Notes |
|---|---|---|---|
| **Wave 1** | **WP-D1** (Threshold+Dual Ad8), **WP-D4** (COG output), **WP-D6** (Dinf+AreaDinf), **WP-D7-PartA** (Memory-cap slowdown fix) | ~4 days | Zero file conflicts between WP-D4, WP-D6, and WP-D7-PartA; WP-D1 finishes in ~2 days and unblocks WP-D2 early! |
| **Wave 2** | **WP-D2** (StreamNet + `--emulate-ranks` + `.shp`), **WP-D3** (Polygonize core + GeoParquet + QA — can prototype against `loganw.tif` immediately while WP-D2 finishes!) | ~5 days | WP-D2 and WP-D3 run almost fully in parallel; only the final GeoParquet attribute join connects them. |
| **Wave 3** | **WP-D5** (Fused in-memory `delineate`), **WP-D7-PartB** (Tiled StreamNet + Tiled Polygonize + Tiled Dinf/AreaDinf) | ~6 days | WP-D5 lands first (~3d) and unblocks early `fim-commander` integration testing on Upper/Middle Guadalupe. |
| **Wave 4** | **WP-D7-PartC** (Tiled `delineate` + 4B Tickfaw validation), **WP-D8** (`fim-commander` PR + parity campaign) | ~3 days | End-to-end verification against retained C++ units. |

**Total effort:** ~26–33 agent-days sequential; **~16–18 calendar days** on the critical path (`WP-D1 -> WP-D2 -> WP-D5 -> WP-D7-PartB/C -> WP-D8`) with 3–4 agents working in parallel.

---

## 5. Risks & Mitigations

| # | Risk | Severity | Concrete Mitigation |
|---|---|---|---|
| **R1** | **Subtle `N`-rank numbering divergence in `--emulate-ranks N`** (e.g., streams zig-zagging across a strip boundary multiple times, `ny == 1`, `k >= 3` confluences with tied Strahler orders, mandatory `-o` junctions at headwaters or terminals, or `TotalY % N != 0`). | **High** | Faithful port of `linearpart.h:132-135` + `streamnet.cpp:673-1069` round-synchronous FIFO + `linkSet` LIFO transfer on the sparse stream graph. Build a dedicated adversarial test generator (tiny 20×20 DEMs with multi-way confluences, boundary zig-zags, mandatory junctions, `N = 1, 2, 3, 4, 7, 8, 16`) and verify **100% exact diff = 0** on `LINKNO`, `tree.dat`, `coord.dat`, `streams.shp`, and `-w` against C++ `mpiexec -n N streamnet`. |
| **R2** | **Catchment polygon canonical mismatch on degenerate raster topologies** (diagonal pinch points, two holes touching at a corner, holes touching outer boundary, bullseye nested islands, tile seams splitting a pinch vertex). | **High** | Algorithm is already mathematically proved and empirically verified (**0/312 mismatches at `tolerance=0.0`**) using the 4-connected left-turn 16-case LUT + `split_simple_rings` + topmost-east `(x1+0.5, y1+0.5)` integer hole-to-shell assignment + GDAL exact `(gt[0] + c*gt[1]) + r*gt[2]`. Add a tiled seam-fuzz test (testing the same 110 grids at `--tile-size 3, 4, 5, 7, 8`!) to prove tile boundaries never break pinch-splitting or collinear simplification. |
| **R3** | **Tiled `AreaDinf` cyclic tile SCCs or fan-out memory blowup** on wide convex flats/ridges in 4B-cell DEMs. | **Medium–High** | Never build an $O(P^2)$ entry-to-exit transfer matrix. Use the $O(P)$ `BorderTable` tile-DAG + SCC relaxation design (WP-D7): non-SCC tiles run once in topological order; SCC tiles converge via incremental perimeter deltas. Instrument max SCC size & relaxation rounds in `--profile-json` and stress-test on ELC (79% flat) and Tickfaw (43% flat). |
| **R4** | **DBF float rounding vs full-precision GeoParquet attributes (`streams.geoparquet`).** Legacy `fim-commander` reads `streams.shp` (`.dbf` rounds `Length`, `DSContArea`, `USContArea`, `DOUT*` to 1 decimal, `strmDrop` to 2, `Slope` to 12), whereas direct Rust `streams.geoparquet` has full `f64`. | **Medium** | Document explicitly and match `streams.shp` DBF formatting in WP-D2; in WP-D3 `streams.geoparquet`, verify downstream ROG stages (`conflate.py`, `rank.py`) — they only consume `terrain_stream_id`, `downstream_terrain_stream_id`, `original_strahler_order`, and `geometry`! For strict parity diffs against legacy `streams.geoparquet`, either apply matching DBF-decimal rounding in `delineate` or assert exact integer/geometry match and `atol=0.1` on `.1`-rounded DBF fields. |
| **R5** | **GeoParquet CRS / dtype / bbox metadata incompatibility with `geopandas` / `pyarrow`.** | **Medium** | Set `FieldDef.width = 18` for all integer fields (ensuring `Int64`, not `Int32`, per `terrio` `geoparquet.rs:1361`). Add an automated Python parity test reading all 3 Rust-written `.geoparquet` files with `geopandas.read_parquet()`, asserting `gdf.crs == raster.crs`, exact column names/dtypes, valid WKB, and successful `.clip(model_domain)`! |
| **R6** | **`CogWriter` streaming memory & temp disk usage on 4B cells.** Opening 4 `CogWriter`s concurrently at $W = 42,810$ would hold ~1.2 GiB in row/overview buffers and ~4–6 GiB temp spools. | **Medium** | Stage COG lifetimes so at most 1–2 `CogWriter`s are open concurrently (`filled_dem` in Pass B, `flow_direction` in Pass D, `flow_accumulation_sqmi` + `edge_contamination` in Pass E); account for `CogWriter` row-band memory inside `pipeline_tiled::plan()`, and place spools in `--scratch-dir` (or output dir) with clear disk-headroom reporting. |
| **R7** | **`huc8_clip.py` (PR #680) breaking if native rasters are omitted.** | **Low–Medium** | `fim-commander` invokes `taudem-fast delineate --write-native-rasters`, guaranteeing `stream_mask.tif`, `catchment_labels.tif`, and `original_strahler_order.tif` exist alongside the 4 COGs. |
| **R8** | **US Survey Foot vs International Foot `area_sqmi` / `flow_accumulation_sqmi` drift.** | **Medium** | Verify `terrio`'s CRS linear-unit meters-per-unit factor matches `rasterio.crs.CRS.linear_units_factor` (`0.3048006096012192` for US Survey Foot, `0.3048` for International Foot, `1.0` for meters), and test on both US-ft (ELC, Guadalupe) and meter (Spring Creek, RAS 7.0) terrains! |

---

## 6. Expected Performance & Memory Budget

Projections calibrated directly from measured Phase 1 CLB-t3 numbers (6 cores, Intel i9-11900, ZFS SSD; `bench/results/clb-t3-real-lidar-2026-11.md`) and `fim-commander` PR #676/#677 measurements.

### Per-Stage Breakdown (6 threads, `d8` delineation, `--write-native-rasters`)

| Stage | $10^8$ cells (In-Mem) | $6\times 10^8$ cells (In-Mem, e.g. Mid. Guadalupe / Lake Maurepas) | $4\times 10^9$ cells (Tiled 8G cap, e.g. Tickfaw) | Memory Scaling |
|---|---|---|---|---|
| **DEM Read + PitRemove** | ~1.5 s | ~9.5 s | ~65 s (Pass A + B) | In-mem: 4 B/cell (reused); Tiled: bounded |
| **D8FlowDir** | ~1.5 s | ~10.0 s | ~55 s (Pass B + C, post-WP-D7 fix) | In-mem: +1 B/cell (`p`); Tiled: bounded |
| **Dual AreaD8 (unchecked + edge)** | ~1.2 s | ~8.0 s | ~40 s (Pass D + E) | In-mem: +4.1 B/cell (`ad8` + edge bits); Tiled: bounded |
| **Threshold + StreamNet (`--emulate-ranks 8` + `-w`)** | ~0.8 s | ~5.0 s | ~30 s (sparse solve <1 s + tiled `-w`) | In-mem: drop `fel`/`ad8`, +4 B/cell (`w`); Tiled: ~300 MiB sparse |
| **Polygonize + GeoParquet (`subcatchments`, `streams`, `outlets`) + Edge QA** | ~0.9 s | ~5.5 s | ~35 s (fused w/ `-w` + stitch + Parquet) | ~0.1–0.3 B/cell (corners only: ~64 MiB @ 600M, ~320 MiB @ 4B) |
| **4 Float32 COGs (LZW + CUBIC overviews) + 3 Native GeoTIFFs** | ~2.5 s | ~15.0 s | ~95 s (streamed per tile-row band) | ~250–350 MiB row-band window (constant in height) |
| **End-to-End Total (`d8`)** | **~8–10 s** | **~50–58 s** | **~310–340 s (~5.5 min)** | **Peak RSS: ~1.1 GiB (100M) / ~6.2 GiB (600M) / ≤7.8 GiB (4B @ 8G cap)** |
| **Additional for `dinfinity` (`DinfFlowDir` + Dual `AreaDinf`)** | +2.5 s | +18 s | +110 s | In-mem peak: ~12.5 B/cell (~7.5 GiB @ 600M); Tiled: ≤8.0 GiB @ 8G cap |

### Comparison vs Legacy Baseline

| Terrain | Cells | Legacy C++/MPI + Python | PR #676 Hybrid (Rust D8 only) | Phase 2 `taudem-fast delineate` (Projected) | End-to-End Speedup |
|---|---|---|---|---|---|
| Upper Guadalupe | 76.8M | 153.6 s | 119.6 s | **~7–9 s** | **~17×–22×** |
| Middle Guadalupe | 601.3M | >1,400 s (D8 alone 1,283 s) | ~200+ s | **~50–58 s** | **~25×+** |
| Tickfaw WS1 | 3,991.4M | Impossible (>90 GiB RAM) | Impossible | **~5.5 min at <8 GiB RAM** | **Enables 4B-cell runs on 16–32 GiB nodes** |

---

## 7. Test Data & Parity Harness Inventory

### Existing Reference Datasets to Wire into `bench/cases.json` & `bench/parity.py`

1. **`G:\GH\TauDEM-Test-Data` (Official C++ TauDEM Reference Suite):**
   - `ReferenceResult/Base/`: `logan.tif` (projected, 30 m) -> `loganfel.tif`, `loganp.tif`, `logansd8.tif`, `loganad8.tif`, `loganad8nf.tif` (`-nc`), `logansrc.tif`, `logansrc1.tif`, `logansrc2.tif`, `loganord3.tif`, `loganw.tif`, `logantree.dat`, `logancoord.dat`, `logannet.{shp,shx,dbf,prj}`, `loganang.tif`, `loganslp.tif`, `logansca.tif`, `loganscanf.tif`, `demDoubleang.tif`, `demDoublesca.tif`, `topo3fel1ang.tif`, `topo3fel1sca.tif`.
   - `ReferenceResult/streamnet_data/`: `loganfel.tif`, `loganp.tif`, `loganad8.tif`, `logansrc.tif`, `loganord3.tif`, `loganw.tif`, `logantree.dat`, `logancoord.dat`, `logannet1.{shp,shx,dbf,prj}` (2D PolyLine type 3, 17 DBF fields verified).
   - `ReferenceResult/AreaDinf/`: `loganang.tif`, `logansca_1..9.tif` (checked, `-nc`, weighted, outlets).
   - `ReferenceResult/Geographic/`: `enogeo.tif` (WGS84 geographic degrees — tests `geotoLength` ellipsoid spacing across `d8`, `dinf`, `areadinf`, and `streamnet` `Length`/`StraightL`!).
2. **`H:\work\TauDEM-fast-terrains` (Real HEC-RAS / FEMA LiDAR Terrains):**
   - `SpringCreek` (`SpringCreek.terrain.tif`, 55.5M cells, 3 m, LZW 1-row striped, 12.7% flat) — fast real-world full-chain C++ vs Rust parity test (both `d8` and `dinfinity`).
   - `RAS70_Template` (`Terrain.dem_mosaic_5070_basin_extent.tif`, 83.2M cells, 3 m, 16.8% flat).
   - `RBFS_East_CUDEM` (`Terrain.cudem_ft.tif`, 924.6M cells, 9 ft, 70.1% flat).
   - `ELC` (`2022LiDAR+CoNED.2022LiDAR+CoNED.tif`, 1,138.8M cells, 3 ft, 79.0% flat) — primary tiled memory-cap regression benchmark (`2G` vs `4G`).
   - Plus CLB-t3 `/home/clb/scratch` copies: Muncie (35.8M, 73% flat), Lake Maurepas (608M, 48% flat), Amite WA1 (1,284M, 25% flat), Tickfaw WS1 (3,991M, 43% flat).
3. **Retained `fim-commander` Slurm Parity Units:**
   - **Upper Guadalupe** (76.8M cells) — retained C++ `taudem-delineate` outputs.
   - **Middle Guadalupe** (601.3M cells, 10,109 catchments) — retained C++ `taudem-delineate` outputs.

### Extensions to `bench/parity.py`
Extend `bench/parity.py` with four new deterministic comparators so every WP has an automated CI/benchmark gate:
1. **`compare-streamnet`:** Exact diff of `ord` (`i16`), `w` (`i32`), `tree.dat` (exact integer columns & line order), `coord.dat` (exact line order, float `atol=1e-5` / exact string match), and `streams.shp` (exact feature count, FID order, PolyLine vertices, and all 17 DBF fields).
2. **`compare-polygons`:** Reads two `subcatchments.geoparquet` files via `geopandas`, checks CRS equality, exact ID set equality, exact attributes (`downstream_terrain_stream_id`, `original_strahler_order`, `terrain_catchment_id`, `basin_id`, `edge_contaminated`), `area_sqmi` (`rtol=1e-12`), and per-ID `shapely.normalize(a).equals_exact(shapely.normalize(b), 0.0)`.
3. **`compare-cog`:** Validates COG layout (`LAYOUT=COG`, 512×512 tiles, LZW, float32, `-9999.0`, power-of-2 overviews), exact full-resolution pixel/mask identity (`max_diff = 0`, `mask_delta = 0`), and overview fidelity.
4. **`compare-delineate`:** End-to-end validator running all of the above plus `streams.geoparquet`, `outlets.geoparquet`, and `qa.json` exact field-by-field comparison.
