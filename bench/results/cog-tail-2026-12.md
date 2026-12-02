# Streaming COGs in tiled delineation

## Baseline

TauDEM-fast main was `6f9f4575a7d2f67d1fcbdcb1007d2711f1b3133a`,
with Terrio at `997b3a82d1c219f7303e1dd1d8fae3106453521d`. The ELC
2022 LiDAR + CoNED DEM has 35,999 columns and 31,635 rows. The local
`elc.tif` copy has SHA-256
`609f77589cb209082d1ae705747723052c9c99db29cc5639a45b7091eab6bc33`.
[Source terrain inventory](clb-t3-real-lidar-2026-11.md)

The baseline already queued LZW tile compression on Terrio's worker
pool. The writer thread assembled each input slab and waited for
unmasked overview block rows, whose individual blocks could run in
parallel. On the profiled 2G run, accumulation waited 56.7 s for a
writer slot and edge contamination waited 35.3 s. Final spool layout
took 0.04–2.06 s per product.

A Windows instruction-pointer sampler attached late in the 2G run and
resolved addresses against the release executable. In the interval
covering the writer tail, the two LZW encoders accounted for 748 resolved
samples and the two leading CUBIC filter loops for 856. The most common
other writer-side samples were tile packing and slab handling. These
counts describe where sampled threads were executing. They exclude
unresolved system and wait frames.

## Changes

Terrio queues unmasked overview block rows on the pool alongside tile
compression, using the existing bounded queue and in-order delivery.
A row submission can transfer its slab directly to the writer. For
finite Float32 CUBIC blocks with full validity, the weighted horizontal
pass reuses the weight sums and the vertical pass visits contiguous
rows in tap order. A constant block computes one horizontal row.
Fully invalid blocks produce nodata directly.

TauDEM transfers tile and slab buffers by ownership. D8 directions
and edge flags occupy one byte per cached cell and expand to Float32
as the writer assembles a slab. D-infinity angles use Float32 throughout.
Checked accumulation is submitted ahead of edge contamination. The
planner can reserve two writers at 4G and 8G on ELC, with one writer
at 2G. The D8 pipeline stages these byte codes when the directions
settle, including with one writer slot.

An exploratory build opened another writer slot after PitRemove
released its graph. Its 2G run took 159.3 s, with 18.2 s in watershed
tile labeling and 37.2 s waiting for COG writers. The final build
uses a fixed writer-slot allowance and stages the categorical rasters
in fewer bytes. At 2G, staging directions early cut the measured wait
for an accumulation writer slot from 25.1 to 19.1 s.

## ELC D8 timings and peak RSS

Windows, Intel Core i9-11900KF, local ELC copy and scratch, six requested
workers, eight emulated ranks, 1 sq mi and checked area. Each column is a
single profiled run. The workstation was shared during this investigation
and throughput varied across runs. Peak RSS is the process peak working set.

| Stage | 2G before | 2G after | 4G before | 4G after | 8G before | 8G after |
|---|---:|---:|---:|---:|---:|---:|
| Pass A, PitRemove graph | 14.21 | 11.76 | 15.62 | 10.52 | 13.92 | 10.95 |
| Pass B, fill and steep D8 | 27.12 | 27.20 | 30.37 | 24.04 | 28.47 | 24.33 |
| Pass C, flats | 36.15 | 28.90 | 32.21 | 27.21 | 32.11 | 24.99 |
| Pass D and perimeter solve, AreaD8 | 9.34 | 6.17 | 8.25 | 5.80 | 4.74 | 5.79 |
| Pass E, AreaD8 output and Threshold hits | 14.35 | 11.39 | 17.46 | 13.78 | 18.20 | 9.94 |
| StreamNet and elevation reads | 0.90 | 0.96 | 1.10 | 1.07 | 1.38 | 1.17 |
| Watershed perimeter and tiles | 6.20 | 6.28 | 7.81 | 8.51 | 13.55 | 11.73 |
| Polygonize and vector files | 4.33 | 2.86 | 3.19 | 2.88 | 4.22 | 2.74 |
| Wait for COG writers | 65.63 | 30.16 | 53.84 | 22.85 | 53.66 | 23.19 |
| Total (s) | 178.39 | 125.86 | 169.98 | 116.75 | 170.36 | 114.93 |
| Peak RSS (GiB) | 1.04 | 1.10 | 2.58 | 2.81 | 4.34 | 4.65 |

The approximately 100 s wall-time target remains open.
Elapsed time excluding the two explicit writer joins was 112.8, 116.1 and 116.7 s on
main and 95.7, 93.9 and 91.7 s after the change. Those figures still include
computation overlapped with active writers.

### Writer activity at 2G

Times are wall seconds per writer and can overlap other stages. Feeding
Terrio includes backpressure from its compression and overview queues.

| Product | Assemble before | Assemble after | Feed before | Feed after | Slot before | Slot after | Finalize before | Finalize after |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `filled_dem` | 9.63 | 10.55 | 42.67 | 16.51 | 0.00 | 0.00 | 2.06 | 2.02 |
| `flow_direction` | 8.58 | 7.21 | 35.34 | 18.53 | 0.00 | 0.00 | 0.77 | 1.53 |
| `flow_accumulation_sqmi` | 7.60 | 7.52 | 20.79 | 9.83 | 56.74 | 19.11 | 1.78 | 1.45 |
| `edge_contamination` | 4.70 | 2.52 | 16.71 | 8.11 | 35.26 | 37.91 | 0.04 | 0.15 |

## Parity and validation

- ELC D8 at 2G, 4G and 8G matched current main in all eight SHA-256 checks
  at each cap. The checked network contains 235,483 stream cells and 99 links.
- Logan at 64, 100 and automatic tile sizes and Spring Creek at 2G matched
  all eight published files in both D8 and D-infinity.
- ELC D-infinity at 2G also matched all eight files. Its run took
  603.9 s before and 454.3 s after, at
  1.15 and 1.26 GiB peak RSS respectively.
  These timings include the D-infinity computation and concurrent
  workstation build activity. This full-size run used the first
  TauDEM implementation commit. The follow-up only changes D8
  direction staging.
- Both modes' optional native rasters on Logan and Spring Creek matched in
  sample bits, masks and grid metadata. The native vector and network
  files matched by SHA-256.
- `cargo test --release --locked` passed 117 tests, with three marked ignored.
  Terrio's 92 GeoTIFF writer tests, overview regressions, workspace Clippy and
  WebAssembly GeoTIFF build passed. The Python comparison against GDAL
  3.12.2 completed with five passes and 20 unexpected passes from the
  suite's expected-failure marks.

The D8 measurements use implementation commits `c85b21c` and `766970a`.
The release builds started before their respective local commits, so
the receipts report each build's parent SHA. Their Terrio source
identifies the tested pin.

## Reproduce

Build the baseline and changed revisions with `cargo build --release
--locked` in `rust/`. Use a local copy of ELC and a local output and
scratch directory for each run.

```powershell
$env:RAYON_NUM_THREADS = '6'
& $exe delineate -z $dem --out $out --stream-area-sqmi 1 --mode tiled `
  --max-memory $cap --scratch-dir "$out/scratch" `
  --profile-json "$out/profile.json" --receipt-json "$out/receipt.json"
```

Use the same arguments with `--flow-direction-method dinfinity` for the
ELC D-infinity check. Logan uses 0.05 sq mi at 2G with `--tile-size 64`,
`--tile-size 100` and the automatic tile plan. Spring Creek uses
0.05 sq mi at 2G with `--no-edge-check`. Request native outputs for those
smaller cases with `--write-native-rasters`. Compare the four COGs,
three GeoParquets, and `qa.json` by SHA-256.
[Prior D8 commands](wp-d7b-tiled-delineate-2026-12.md) ·
[Prior D-infinity commands](wp-d6-dinfinity-delineate-2026-12.md)

## Dependency review

The change advances the Terrio git pin while retaining Terrio 0.10.0
and Terrio CRS 0.3.0. TauDEM pins `00c61e45979ab0d68064fd781a3562dbd9144219`.
Terrio PR #51 adds the Python platform test gate at its head.
The latest upstream release reviewed on December 2 was 0.11.0, published
December 1. Its faster LZW decoding is on the
read path. The outside-call pool contention fix was already in the
baseline pin. The changed writer uses the new fork revision's owned
row API and keeps the existing LZW encoder. Rayon 1.12.0 and LZ4 Flex
0.14.2 retain their locked versions.
[Upstream Terrio release](https://github.com/opengeos/terrio/releases/tag/v0.11.0) ·
[Terrio advisory list](https://github.com/opengeos/terrio/security/advisories) ·
[Original Terrio pin](https://github.com/CLB-Engineering-Corporation/terrio/commit/997b3a82d1c219f7303e1dd1d8fae3106453521d) ·
[Rayon 1.12.0](https://github.com/rayon-rs/rayon/releases/tag/v1.12.0)
[Terrio writer PR](https://github.com/CLB-Engineering-Corporation/terrio/pull/51)
