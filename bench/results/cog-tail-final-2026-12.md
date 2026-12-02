# Final COG writer tail optimization in tiled delineation

## Baseline

TauDEM-fast `main` was `2f88bb6` (`2f88bb6d093c40d46f505f0a214a99d99935ffbb`,
following [the prior COG streaming pass](cog-tail-2026-12.md)), pinning Terrio
at `00c61e45979ab0d68064fd781a3562dbd9144219` (merged as
[Terrio PR #51](https://github.com/CLB-Engineering-Corporation/terrio/pull/51)).
The ELC 2022 LiDAR + CoNED DEM has 35,999 columns and 31,635 rows
(1,138,828,365 cells), with SHA-256
`609f77589cb209082d1ae705747723052c9c99db29cc5639a45b7091eab6bc33`.
[Source terrain inventory](clb-t3-real-lidar-2026-11.md)

After PR #51, tiled `taudem-fast delineate` on ELC still spent 21–29 s in
`finish_cogs` waiting on COG writers after watershed tile labeling, with total
wall times of 106.5–120.1 s across `--max-memory 2G`, `4G`, and `8G`. Three
bottlenecks drove that tail:

1. **Per-tile LZW encoding and Float32 cubic overviews in Terrio**: LZW cleared
   and hashed every two-byte prefix and packed bits byte-by-byte; cubic
   overviews copied entire 512-row slabs into each overview build and ran the
   generic scalar path for tiles with nodata.
2. **Writer scheduling and polygonize barrier in TauDEM**: `finish_cogs` ran
   before `write.streams`, `polygonize`, and `write.vectors`, and at `2G` the
   single writer slot held throughout Passes A–E stayed at one slot even after
   Pass C dropped the 960 MiB PitRemove/D8 flat perimeter tables.
3. **Slab assembly and tile-cache allocations**: Float32 tile prefiltering used
   a generic byte-lane loop, spilled tile reads allocated a fresh blob buffer
   per read, and COG slab assembly allocated a fresh 1 MiB tile buffer per
   decompressed tile (triggering Windows `VirtualAlloc`/`VirtualFree` page
   faults on every tile).

## Changes

### Terrio ([PR #52](https://github.com/CLB-Engineering-Corporation/terrio/pull/52), `fbf19572be73091449bcc5a30b041023e3024ec5`)

- **Whole-chunk TIFF LZW (`crates/terrio/src/drivers/tiff_lzw.rs`)**: Added an
  epoch-tagged 64K two-byte `pairs` table, an epoch-tagged direct-mapped 8-byte
  prefix-jump witness table (`JumpEntry`) for multi-byte matches, and a 64-bit
  bit accumulator with a 4 KiB stack staging buffer. Output remains
  bit-identical to `weezl 0.2.1` (including its 17th-successor rule, early width
  switches, final EOI width adjustment, and collision-budget fallback).
- **Float32 GDAL cubic overviews (`crates/terrio/src/drivers/gdal_overview.rs`)**:
  Added a bit-exact `Float32` GDAL cubic block-row fast path with single-pass
  nodata range scanning, `avx2_rows!` vertical kernels on `x86_64`, and
  multi-slab (`SourceSlab` / `MaskSlab`) inputs (`block_row_slabs`).
- **Zero-copy streaming slabs and buffered spools (`crates/terrio/src/drivers/gtiff_write.rs`, `crates/terrio/src/pixel.rs`)**:
  Shared submitted `Arc<RasterData>` slabs directly across tile compression and
  overview builds (`CogBuild::slabs` / `mask_slabs`, coalescing only after
  `MAX_BUILD_SLABS = 8` small slabs); submitted full-resolution tile compression
  before overview block-row jobs in `CogWriter::push` so both overlap on the
  pool; reused per-worker chunk/LZW scratch (`ChunkScratch`) with native
  little-endian slice copies (`Pixel::put_le_slice`) and reused the predictor-3
  row scratch buffer; buffered mask spool writes (`64 KiB`) and released the
  output `BufWriter` buffer before allocating a reusable spool copy buffer (up
  to `1 MiB`) in `CogWriter::finish`, avoiding `std::io::copy`'s `8 KiB`
  syscalls with zero net peak heap growth; updated `CogWriter::call_bytes` and
  `Encoder::SCRATCH_BYTES` so declared-size bounds stay strict.

### TauDEM-fast

- **Overlap COGs with vector stages (`rust/src/delineate_tiled.rs`)**: Deferred
  `finish_cogs` past `write_streams`, `polygonize`, and `write_vectors`
  whenever `polygon_reserve + active_cog_slots * writer_bytes <= post_e.effective`,
  charging the live COG buffers against `polygonize::GraphBudget` so tight caps
  still finish COGs first rather than raising `--max-memory`.
- **Pass-E and post-E second writer slot (`rust/src/cog.rs`, `rust/src/tiled_pipeline.rs`, `rust/src/delineate_tiled.rs`)**:
  Updated `cog::streaming_bytes(width)` from `8` to `6` slabs (422 MiB on ELC,
  above the measured ~400 MiB per-writer peak after Terrio's zero-copy slabs)
  while guarding `plan_for(2)` so two-slot Pass A–D plans never shrink tile
  size, worker count, or halve the cache. When `2G` runs Passes A–D with one
  slot to protect the tile cache (now 324 MiB instead of 192 MiB), a second
  `WriterSlots` permit is granted as Pass E begins (once Pass C drops its 960
  MiB flat perimeter structures) if two writers fit within the requested budget
  — eliminating `flow_accumulation_sqmi`'s 17.5 s slot wait at `2G`.
- **Allocation-free tile decode and LUT expansion (`rust/src/cog.rs`, `rust/src/tiling/store.rs`, `rust/src/tiling/codec.rs`)**:
  Added a specialized 4-byte `Prefilter::Shuffle` (`forward_shuffle4` /
  `inverse_shuffle4`), reused a thread-local spill read buffer in `TileCache`,
  added `TileStore::take_into` to reuse one tile decode buffer per COG writer
  thread instead of allocating per tile, recycled up to 8 float buffers per
  writer, and expanded byte codes with a 256-entry `DIRECTION_LUT`. Keeping
  slab assembly on the dedicated `taudem-cog-*` OS threads avoids queueing
  assembly behind Terrio's Rayon pool jobs.

## ELC D8 timings and peak RSS

Windows, Intel Core i9-11900KF (8 physical cores), local ELC copy and scratch,
`RAYON_NUM_THREADS=6`, eight emulated ranks, `--stream-area-sqmi 1`, checked
area. Each memory cap was measured in an interleaved back-to-back pair
(`baseline 2f88bb6` immediately followed by the candidate build pinning Terrio
`1d2ce3f1`) under the same workstation conditions. This workstation is shared
with interactive and background activity, so absolute times can vary across
sessions; the paired deltas isolate the effect of these changes. Peak RSS is
the process peak working set.

| Stage | 2G before | 2G after | 4G before | 4G after | 8G before | 8G after |
|---|---:|---:|---:|---:|---:|---:|
| Pass A, PitRemove graph | 11.60 | 11.05 | 9.75 | 10.57 | 9.54 | 11.02 |
| Pass B, fill and steep D8 | 27.62 | 21.03 | 21.55 | 19.60 | 22.25 | 20.46 |
| Pass C, flats | 26.87 | 25.62 | 25.47 | 23.71 | 23.32 | 22.37 |
| Pass D and perimeter solve, AreaD8 | 5.34 | 5.01 | 5.06 | 4.95 | 5.51 | 5.51 |
| Pass E, AreaD8 output and Threshold hits | 9.80 | 10.28 | 12.52 | 12.11 | 9.38 | 9.07 |
| StreamNet and elevation reads | 0.77 | 0.85 | 0.99 | 1.37 | 1.10 | 1.09 |
| Watershed perimeter and tiles | 6.14 | 6.15 | 8.07 | 8.42 | 11.67 | 10.05 |
| Polygonize and vector files | 2.83 | 4.66 | 2.79 | 5.08 | 2.65 | 4.64 |
| Wait for COG writers | 28.91 | 11.43 | 23.50 | 7.18 | 20.99 | 8.26 |
| **Total (s)** | **120.08** | **96.16** | **109.82** | **93.10** | **106.53** | **92.55** |
| Peak RSS (GiB) | 1.03 | 1.14 | 2.85 | 2.71 | 4.72 | 4.64 |
| Peak heap (GiB) | 1.06 | 1.20 | 2.55 | 2.45 | 4.43 | 4.32 |
| Peak spilled (MiB) | 2,081.96 | 1,510.20 | 528.66 | 189.17 | 0.00 | 0.00 |

Every cap now finishes below the ~100 s target (`96.16 s` at `2G`, `93.10 s` at
`4G`, `92.55 s` at `8G`) with peak RSS comfortably inside each cap (`1.14`,
`2.71`, and `4.64 GiB`; `4G` and `8G` also lower peak RSS relative to
baseline). Wait for COG writers (`tiled_pipeline.finish_writers` +
`finish_cogs`) dropped by 60–70% across all three caps (`28.91 -> 11.43 s` at
`2G`, `23.50 -> 7.18 s` at `4G`, `20.99 -> 8.26 s` at `8G`), and `2G` and `4G`
cache spilling dropped by 27.5% and 64.2% respectively.

### Writer activity

Times are wall seconds per writer thread and overlap concurrent pipeline stages
and the second active COG writer. `Join` is the explicit blocking wait in
`finish_cogs` (`write.cog.<product>.finish_us`).

#### 2G

| Product | Assemble before | Assemble after | Feed before | Feed after | Slot before | Slot after | Finalize before | Finalize after | Join before | Join after |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `filled_dem` | 10.24 | 6.53 | 17.97 | 7.99 | 0.00 | 0.00 | 1.76 | 1.44 | 0.00 | 0.00 |
| `flow_direction` | 6.26 | 7.96 | 17.12 | 14.77 | 0.00 | 0.00 | 1.08 | 2.87 | 0.83 | 0.00 |
| `flow_accumulation_sqmi` | 7.02 | 13.48 | 9.28 | 17.85 | 17.45 | 0.00 | 1.46 | 1.71 | 17.76 | 11.19 |
| `edge_contamination` | 2.44 | 4.16 | 7.74 | 9.08 | 35.21 | 18.79 | 0.14 | 0.08 | 10.32 | 0.24 |

#### 4G

| Product | Assemble before | Assemble after | Feed before | Feed after | Slot before | Slot after | Finalize before | Finalize after | Join before | Join after |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `filled_dem` | 4.42 | 3.34 | 15.08 | 7.87 | 0.00 | 0.00 | 1.90 | 1.58 | 0.00 | 0.00 |
| `flow_direction` | 6.74 | 5.78 | 25.57 | 17.43 | 0.00 | 0.00 | 1.93 | 2.49 | 6.09 | 0.00 |
| `flow_accumulation_sqmi` | 12.14 | 11.08 | 27.67 | 20.69 | 0.00 | 0.00 | 2.51 | 2.29 | 14.72 | 7.15 |
| `edge_contamination` | 3.63 | 4.32 | 13.64 | 9.90 | 27.59 | 19.19 | 0.13 | 0.11 | 2.68 | 0.02 |

#### 8G

| Product | Assemble before | Assemble after | Feed before | Feed after | Slot before | Slot after | Finalize before | Finalize after | Join before | Join after |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `filled_dem` | 4.10 | 3.65 | 14.89 | 8.46 | 0.00 | 0.00 | 1.65 | 1.89 | 0.00 | 0.00 |
| `flow_direction` | 6.84 | 5.82 | 24.50 | 18.86 | 0.00 | 0.00 | 1.77 | 3.61 | 4.32 | 0.00 |
| `flow_accumulation_sqmi` | 8.66 | 8.35 | 27.03 | 21.47 | 0.00 | 0.00 | 2.96 | 2.56 | 12.25 | 7.58 |
| `edge_contamination` | 3.75 | 3.89 | 12.76 | 7.37 | 26.38 | 21.69 | 0.16 | 0.10 | 4.42 | 0.68 |

### Why ~7–11 s remains on `flow_accumulation_sqmi`

Three of the four COG products now finish with zero or sub-second blocking wait
across all caps: `filled_dem` (`0.00 s`), `flow_direction` (`0.00 s`), and
`edge_contamination` (`0.02–0.68 s`). Only `flow_accumulation_sqmi` still joins
after `write.vectors` (`7.15 s` at `4G`, `7.58 s` at `8G`, `11.19 s` at `2G`).
That remaining wait is set by the post-Pass-E work floor under
`RAYON_NUM_THREADS=6`:

- `flow_accumulation_sqmi` cannot start until Pass E begins (`t ≈ 59–63 s` on
  `4G`/`8G`, `63 s` on `2G`). Only `~22–26 s` of non-COG work remains after
  Pass E starts (`Pass E`, `StreamNet`, `Watershed`, `Polygonize`, and
  GeoParquet vector output).
- During that window the process must complete Pass E (~60–70 CPU-s), the tail
  of `flow_direction` (1.29 GiB COG), `StreamNet` + `Watershed` + `Polygonize`
  + vectors (~45 CPU-s), all of `edge_contamination` (1.14 B cells -> LZW + 6
  cubic overview levels), and all of `flow_accumulation_sqmi` (4.56 GiB raw
  Float32 + 6 cubic overview levels -> **2.47 GiB** compressed LZW COG, plus
  its ~1.7–2.6 s final spool layout copy to disk).
- Even at `8G` with zero cache spilling and zero slot wait on
  `flow_accumulation_sqmi`, all 6 Rayon workers and both active COG assembly
  threads stay saturated from Pass E through `finish_cogs`. At `2G`, spilling
  1.51 GiB of tiles adds ~3–4 s of compressed spill decode and disk reads to
  `flow_accumulation_sqmi` assembly. Eliminating the remaining ~7–11 s without
  relaxing the `RAYON_NUM_THREADS=6` worker cap or altering the GDAL-compatible
  LZW+cubic COG format is bounded by total CPU work and final 2.47 GiB disk
  layout bandwidth.

## Parity and validation

- **ELC D8 (`2G`, `4G`, and `8G`)**: All eight published files matched baseline
  `2f88bb6` by SHA-256 at every cap (and matched identically across `2G`, `4G`,
  and `8G`), producing 235,483 stream cells and 99 links:
  - `filled_dem.tif` (`813,350,386` bytes): `475ea2c5a0369b9428cdfe0f970615a9e1b1d59dd8943d5c13d9e8bc3a0be45a`
  - `flow_direction.tif` (`1,288,159,101` bytes): `315ef15a9985a191494cc9215110cb3d5143294c6eed20332ff86065055b66be`
  - `flow_accumulation_sqmi.tif` (`2,473,092,139` bytes): `c7dc401693181aada333ae21b0a85bd28a5de56a786aeea8cd0386be192c5cfc`
  - `edge_contamination.tif` (`30,125,023` bytes): `955a498be677c5aa7ab17398ca9a448e11fd97e8e7308356440948945f5318dc`
  - `subcatchments.geoparquet` (`10,759,064` bytes): `5d64a51364de505916741ac7cbdd32093b5e2639c2acb16c3dff4bf85674b09f`
  - `streams.geoparquet` (`1,761,890` bytes): `c1ab3ebe14ce6bbb227f763838f2ab10bfb1ec4b83ba54e24fc2acf17a66c9b9`
  - `outlets.geoparquet` (`10,867` bytes): `08f0f3d674676b600fb903271ce28f4e30a9a625f78248b0595676871bf3bb21`
  - `qa.json` (`924` bytes): `d7f182f0246edc9bdabe95843c7754f99e064fa891ef8edaee9f4df392c37edf`
- **Logan (`--stream-area-sqmi 0.05`, `2G`)**: All six cases (`d8` and
  `dinfinity` x `--tile-size 64`, `--tile-size 100`, and automatic tile plan)
  matched baseline by SHA-256 across all eight published files.
- **Spring Creek (`--stream-area-sqmi 0.05`, `2G`, `--no-edge-check`)**: Both
  `d8` and `dinfinity` matched baseline by SHA-256 across all eight published
  files (`finish_cogs` dropped to `0.038 s` in D8 and `0.001 s` in D-infinity).
- **TauDEM-fast tests and lint**:
  - `cargo fmt --all -- --check`: pass
  - `cargo clippy --all-targets --locked -- -D warnings`: pass
  - `cargo test --release --locked`: 124 passed, 0 failed, 3 ignored (including
    new unit tests `shuffle4_matches_generic_lanes`,
    `take_into_removes_and_reuses_buffer_across_tiers`, and
    `writer_slots_add_slots_wakes_waiter`)
- **Terrio tests and lint ([PR #52](https://github.com/CLB-Engineering-Corporation/terrio/pull/52))**:
  - `cargo fmt --all -- --check`: pass
  - `cargo clippy --workspace --all-targets -- -D warnings`: pass
  - `cargo build -p terrio --no-default-features --features geotiff --target wasm32-unknown-unknown`: pass
  - `cargo test -p terrio --lib drivers::tiff_lzw`: 7 passed
  - `cargo test -p terrio --lib drivers::gdal_overview`: 8 passed
  - `cargo test -p terrio --lib drivers::gtiff_write`: 114 passed
  - `cargo test -p terrio --test lzw_write_reuse`: 3 passed
  - `cargo test -p terrio --test declared_size`: 28 passed

## Reproduce

Build baseline (`2f88bb6`) and candidate revisions with
`cargo build --release --locked` in `rust/`. Run interleaved pairs on a local
copy of ELC and local output/scratch directories (deleting the large `.tif` and
`.geoparquet` outputs after hashing):

```powershell
$env:RAYON_NUM_THREADS = '6'
& $exe delineate -z $dem --out $out --stream-area-sqmi 1 --mode tiled `
  --max-memory $cap --scratch-dir "$out/scratch" `
  --profile-json "$out/profile.json" --receipt-json "$out/receipt.json"
```

Logan uses `--stream-area-sqmi 0.05 --mode tiled --max-memory 2G` with
`--tile-size 64`, `--tile-size 100`, and automatic tile planning in both
`--flow-direction-method d8` and `dinfinity`. Spring Creek uses
`--stream-area-sqmi 0.05 --mode tiled --max-memory 2G --no-edge-check` in both
`d8` and `dinfinity`. Compare all eight published files by SHA-256.

## Dependency review

Checked on 2026-12-02:

- **Terrio fork**: Advances the `CLB-Engineering-Corporation/terrio` git pin
  from `00c61e45979ab0d68064fd781a3562dbd9144219` (PR #51) to
  `fbf19572be73091449bcc5a30b041023e3024ec5`
  ([PR #52](https://github.com/CLB-Engineering-Corporation/terrio/pull/52),
  based cleanly on fork `main` `ac63dbc2`, with review follow-up `fbf19572`
  making `pixel::copy_native_bytes` length checking unconditional after the
  benchmarked `1d2ce3f1` run), retaining `terrio 0.10.0` and
  `terrio-crs 0.3.0`. Upstream `opengeos/terrio` latest release is `v0.11.0`
  (published 2026-12-01), whose LZW improvement is on the decode/read path and
  does not include the streaming COG writer optimizations in fork PRs #51–#52.
- **`lz4_flex`**: Locked at `0.14.2` (latest on crates.io).
- **`weezl`**: Locked at `0.2.1` inside Terrio (latest on crates.io, retained
  as the LZW collision-budget fallback and oracle).
- **`rayon`**: Locked at `1.12.0` (latest `1.x` release).
