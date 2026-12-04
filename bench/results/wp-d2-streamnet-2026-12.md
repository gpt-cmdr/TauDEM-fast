# WP-D2 StreamNet parity

TauDEM-fast was compared against the installed Windows TauDEM 5.3.7 with MS-MPI on CLB-08. Both engines received the same four input TIFFs at each rank count.

| Fixture | 1 | 2 | 3 | 4 | 8 |
|---|---|---|---|---|---|
| Logan, TauDEM-Test-Data | Exact | Exact | Exact | Exact | Exact |
| EnoGeo, TauDEM-Test-Data | Exact | Exact | Exact | Exact | Exact |
| Spring Creek, 55.5M cells | Exact | Exact | Exact | Exact | Exact |
| Synthetic confluences and strip crossings | Exact | Exact | Exact | Exact | Exact |

Exact means identical Int16 order and Int32 watershed raster samples, byte-identical `tree.dat` and `coord.dat`, and identical GeoPandas feature order, attributes, CRS, and zero-tolerance geometry. The shapefile check also compares all 17 DBF field definitions. Both `DOUTSTART` and `DOUTMID` are `N 16.1` in the C++ reference.

The synthetic grid included three-, four-, and five-way confluences, an isolated terminal, a stream that crossed back and forth over a strip boundary, an invalid off-stream flow cycle, and decimal ties. A separate interior confluence with one row per rank matched at 5 ranks, including the duplicate visits from the two C++ halo scans. The parity harness also matched Logan with `-sw` at 3 ranks.

## Spring Creek timing

The DEM was copied locally and the release Rust pipeline generated `fel.tif`, `p.tif`, `ad8.tif`, and `src.tif` with `-nc -thresh 1000`. The StreamNet measurements are one paired wall-clock run per rank count, including output writes and process startup. They exclude preprocessing and parity comparisons. Rust used `RAYON_NUM_THREADS=8` independently of the emulated process count. Host load varied during the runs.

| Ranks | C++ seconds | Rust seconds | Speedup |
|---:|---:|---:|---:|
| 1 | 140.04 | 13.91 | 10.07× |
| 2 | 64.66 | 7.62 | 8.48× |
| 3 | 25.82 | 5.78 | 4.47× |
| 4 | 22.86 | 3.95 | 5.79× |
| 8 | 13.14 | 5.35 | 2.46× |

## Reproduce the parity runs

Build the Rust CLI with `cargo build --release --locked` in `rust/`. Set `TAUDEM_TEST_DATA` to the fixture checkout and optionally set `TAUDEM_STREAMNET_SPRING_INPUTS` to the directory containing the four prepared Spring Creek TIFFs. Run from `bench/` with `mpiexec` on PATH.

```powershell
foreach ($n in 1,2,3,4,8) {
    uv run --no-project --with geopandas --with rasterio --with psutil python parity.py run `
        --impl 'cpp:C:/Program Files/TauDEM/TauDEM5Exe' `
        --impl 'rs:../rust/target/release/taudem-fast.exe' `
        --cases StreamNet-Logan,StreamNet-EnoGeo,StreamNet-SpringCreek --np $n
    if ($LASTEXITCODE -ne 0) { break }
}
```

## Logan DBF after the #6 fix (2026-12-03)

Recorded for #7 on Windows 11 with C++ TauDEM 5.3.7 and MS-MPI against taudem-fast `--emulate-ranks N` at the same rank count. Input `Input/Base/logan.tif`, steps pitremove, d8flowdir, aread8, threshold, then streamnet. Each run is compared with `bench/streamnet_compare.py`.

| ranks / threshold | rasters (7) | `tree.dat`, `coord.dat` | features | geometry | DBF values differing: before #7 → after |
|---|---|---|---|---|---|
| 1 / 200 | all EXACT | byte-identical | 3,592 | identical | 3 → 0 |
| 4 / 200 | all EXACT | byte-identical | 3,592 | identical | 3 → 0 |
| 8 / 200 | all EXACT | byte-identical | 3,592 | identical | 3 → 0 |
| 1 / 100 | all EXACT | byte-identical | 7,287 | identical | 3 → 0 |
| 4 / 100 | all EXACT | byte-identical | 7,287 | identical | 3 → 0 |
| 8 / 100 | all EXACT | byte-identical | 7,287 | identical | 3 → 0 |

After #7, `streamnet_compare.py` reports `EXACT` for all six: all 17 field descriptors and every record's bytes are equal. Before #7, every difference was in `Slope`, one unit in the 12th decimal (threshold 100: `0.124926757813` vs `0.124926757812`, `0.114428710938` vs `0.114428710937`). The formatter was also checked against `C:\Windows\System32\msvcr120.dll` `_snprintf` with `bench/msvcr120_fixture.py`: two fixtures (seeds 6 and 7), 4,845,915 lines, no differences.

## Integration and scope

`taudem_fast::streamnet::streamnet` takes D8 and source grids plus sparse `StreamSample` values selected with `stream_cells`. It returns `StreamNetwork` with row-major `labels` and `order`, and `links` in feature order. `StreamLink::polyline()` yields outlet-first XY vertices and `StreamLink::metrics` exposes unrounded reach attributes. Each sample can carry an outlet ID for mandatory splits in the library.

The CLI supports in-memory execution and `-sw`. `-o` and `-netlyr` return unsupported-option errors. On Windows, `tree.dat` and `coord.dat` round exact decimal ties away from zero, as 5.3.7's `StreamNet.exe` does. The DBF follows a different runtime: 5.3.7 writes it through GDAL 2.1 (`gdal201.dll`), which links MSVCR120, and that `printf` rounds to 17 significant digits before rounding to the field's decimals. (Correction, 2026-12-03, issue #6: this report first said the DBF used the same tie rule as the text files; that rule gave 3 of 3,592 Logan `Slope` values one unit lower in the 12th decimal.) Other platforms use correctly rounded ties-to-even formatting and their native line endings. The comparison runs used Windows.

TauDEM 5.3.7's outermost-rank halo arithmetic can read uninitialized values when synthetic flow directions are valid at the outer raster edge. A deliberately edge-fed one-row test then produced a missing distance in C++ and a finite distance in Rust. For rank counts above the number of rows, Rust uses the documented final-rank ownership rule. The C++ zero-row partition path was outside the verified matrix.

WP-D7 will need tile-wise stream sample extraction, 64-bit global cell identifiers, and the same virtual strip schedule independent of tile order. For catchment labels, solve the D8 exit-label graph across tile perimeters, propagate the labels within each tile, and stream `-w` and `-ord` output blocks.

Rust uses the existing Terrio 0.10.0 pin. The pinned Terrio shapefile writer fixes integer and real widths internally, so WP-D2 writes the TauDEM schema directly and uses Terrio for GeoTIFF and WKT1. The later fork change restores higher Zstandard encoding levels. StreamNet writes DEFLATE. [Terrio 0.10.0](https://docs.rs/crate/terrio/0.10.0) · [Pinned fork commit](https://github.com/CLB-Engineering-Corporation/terrio/commit/997b3a82) · [Fork change](https://github.com/CLB-Engineering-Corporation/terrio/pull/48)
