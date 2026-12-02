# WP-D7 Part B | Out-of-core D8 delineation

## Design

Pass E extracts the positive Threshold hits and their direction and
contributing area. StreamNet reads the filled COG only at blocks with hits.
The sparse graph uses row-major raster coordinates of machine-word width,
with compact indices for the occupied stream graph. Dense and sparse
StreamNet share the rank-strip FIFO, boundary exchange, and link emission
code.

Each tile resolves its perimeter pixels to a local seed, an exit, or nodata.
A functional graph joins exit pixels to neighboring tile entries and resolves
cross-tile cycles to nodata. With resolved perimeter labels in hand, each
tile can label its interior independently. Order and watershed rasters are
emitted to native tile writers on request. Directions, validity, edge flags
and watershed stripes use the bounded spill cache.

The polygonizer still owns contiguous full-width vertex bands, so the
existing 2-by-2 corner rule and north/south seam stitching run in the same
row-major order. Each tile is divided into short stripes for band reads.
At 93,000 columns the chosen band has 21 rows plus one north halo. Eight
bytes per cell cover labels, edge flags, validity, and the AOI masks at about
15.6 MiB per band, plus about 2.1 MiB for the scanline frontiers. Eight
workers therefore need about 142 MiB for the bands and frontiers. Stream
graph and corner graph sizes have separate admission checks. Dense stream
thresholds and unusually complex catchment boundaries can require a larger
budget.

The dense-grid limit of 4,294,967,295 cells remains in in-memory mode. The
tiled path keeps the established 32-bit per-tile indices and output link IDs.
A unit test reaches stream coordinates above that raster index. End-to-end
measurement used the 1.14-billion-cell ELC DEM.

## COG writing

Terrio already compresses COG tiles on its own worker pool. Its TileEncoder
API is for ordinary tiled GeoTIFFs. The tiled pipeline now stages each
512-row slab once and transfers ownership of full-sized input buffers.
Delineate reserves a slot from each active writer’s first ready row through
finalization. It uses one slot at tighter caps and two when the planner has
room to stage final directions during D8. Writers release files as soon as
their data lands, allowing direction, area and edge COGs to finish during
watershed labelling. This keeps the same LZW, CUBIC, TIFF layout and pixels.
The four writers report slab assembly, encoder feed, slot wait and final
layout times in the profile.

In one concurrent-writer trial at 8G, the direction, area, and edge encoder
feeds each took 54–65 s. Slab assembly consumed 25 s summed over the four
writers. The trial also overlapped build work, so it captures a contention
case and is excluded from the before/after table.

Dependencies were held at Terrio 0.10.0 (CLB fork 997b3a82), Rayon 1.12.0
and LZ4 Flex 0.14.2. Upstream Terrio 0.11.0 (2026-12-01) adds faster LZW
decoding. Its outside-call pool contention fix is already in the pinned
fork. The COG changes use the pinned writer APIs.
[Terrio releases](https://github.com/opengeos/terrio/releases) ·
[Locked Terrio fork commit](https://github.com/CLB-Engineering-Corporation/terrio/commit/997b3a82) ·
[Terrio overview PR](https://github.com/CLB-Engineering-Corporation/terrio/pull/50) ·
[Rayon 1.12.0](https://github.com/rayon-rs/rayon/releases/tag/v1.12.0)

## ELC time and peak RSS

ELC is 35,999 × 31,635 cells. Windows, local NVMe, six workers requested,
eight emulated MPI ranks, 1 sq mi threshold, checked area, default products.
Peak RSS is the Windows process peak working set. Baseline is `4b67bc4`.

| Cap | Before s | After s | Before RSS (GiB) | After RSS (GiB) |
|---|---:|---:|---:|---:|
| 2G | 315.2 | 137.0 | 7.20 | 1.02 |
| 4G | 229.4 | 140.1 | 7.20 | 2.64 |
| 8G | 149.5 | 147.0 | 7.20 | 4.31 |

The separate in-memory reference took 160.5 s at 12.21 GiB
peak RSS. The two other in-memory runs measured 157.5 and
166.4 s and overlapped builds. The older WP-D5 report measured
113.0 s in memory and 217.0 s tiled at 8G. Wall times varied with shared
workstation load. Each table entry is one run.

### Stage breakdown (wall seconds)

| Stage | 2G before | 2G after | 4G before | 4G after | 8G before | 8G after |
|---|---:|---:|---:|---:|---:|---:|
| Pass A, PitRemove graph | 37.78 | 10.81 | 22.93 | 10.91 | 16.05 | 11.94 |
| Pass B, fill and steep D8 | 97.18 | 21.43 | 60.46 | 23.15 | 27.69 | 23.43 |
| Pass C, flats | 62.87 | 27.87 | 37.24 | 28.31 | 27.45 | 30.03 |
| Pass D and perimeter solve, AreaD8 | 30.63 | 6.93 | 17.19 | 6.48 | 6.00 | 4.31 |
| Pass E, AreaD8 output and Threshold hits | 49.39 | 11.54 | 28.63 | 13.09 | 15.83 | 14.87 |
| StreamNet and elevation reads | 12.30 | 0.65 | 22.61 | 0.81 | 12.66 | 1.40 |
| Watershed perimeter and tiles | — | 5.35 | — | 6.99 | — | 13.69 |
| Polygonize and vector files | 2.43 | 2.90 | 3.99 | 2.81 | 2.53 | 3.42 |
| Wait for COG writers | 21.86 | 49.44 | 35.23 | 47.41 | 40.45 | 43.74 |

The baseline StreamNet stage includes dense watershed labelling. COG
waits measure time blocked on writers after the pipeline and after
watershed labelling. At 2G and 4G the shorter pipeline exposes more of
the writer work.

At 8G, staging the final directions in Passes B/C with two
writer slots reduced the measured COG wait from 56.7 to
43.7 s and wall time from 156.9 to 147.0 s compared with one slot.
The older WP-D5 8G run reported 89.7 s of writer wait. The local baseline
already had a 40.5 s wait. COG writing remains the main tail.

## Parity

- Logan at 64, 100 and automatic tile sizes, and Spring Creek at 2G,
  matched the in-memory four COGs, three GeoParquets, QA JSON and native
  stream files byte for byte. Native raster samples and metadata matched
  bit for bit. Native GeoTIFF block layout can vary with tile size.
- All eight default products matched the in-memory ELC SHA-256 hashes
  at 2G, 4G and 8G. ELC produced 235,483 stream cells and 99 links.
- The Spring Creek legacy harness passed with eight C++ MPI ranks,
  0.05 sq mi, unchecked area, AOIs, and tiled Rust at 2G. All 1,276
  links and catchments, the native raster gates, the full-resolution COGs
  and overviews, and the vector and QA gates passed. The legacy source
  was loaded under a package namespace to resolve its relative imports.

## Reproduce

Build the indicated revisions with `cargo build --release --locked`.
Use a local ELC TIFF and a local scratch directory. Run each cap and
then repeat using `--mode in-memory` for the reference.

```powershell
$env:RAYON_NUM_THREADS = "6"
taudem-fast delineate -z $dem --out $out --stream-area-sqmi 1 --mode tiled `
  --max-memory $cap --scratch-dir $scratch --profile-json "$out/profile.json" `
  --receipt-json "$out/receipt.json"
```

Compare the four COGs, three GeoParquets, and QA JSON by SHA-256. Use
`bench/delineate_e2e.py` for the Spring Creek legacy comparison.
