# WP-D5: `taudem-fast delineate` end to end (2026-12)

`taudem-fast delineate` replaces fim-commander's whole `taudem-delineate` stage:
the MPI chain that `build_taudem_commands` plans (PitRemove, D8FlowDir, AreaD8
twice, Threshold, StreamNet) and the Python normalization of
`read_taudem_outputs` and `write_delineation_artifacts`. It reads the DEM once.
`bench/delineate_e2e.py` runs both on one DEM and compares every output.

Machine: CLB-08 (8 threads, shared workstation, Windows 11), C++ TauDEM 5.3.7
with MS-MPI at **8 ranks** (fim-commander's default `mpi_ranks`), Python venv
pinned to fim-commander's taudem-stage lock (geopandas 1.2.0, pandas 2.3.3,
pyarrow 25.0.1, pyogrio 0.13.0, pyproj 3.8.0, rasterio 1.5.2 / GDAL 3.12.2,
shapely 2.1.2) plus rio-cogeo. fim-commander's `delineate.py` read from
`H:\CLB-Repos\fim-commander` (post #676/#677/#680 behaviour of
`build_taudem_commands`, `read_taudem_outputs`, `delineation_edge_qa`,
`write_delineation_artifacts`).

## Parity

Gates, per case:

* native rasters `filled_dem`, `d8`, `d8_slope`, `d8_area_cells`,
  `d8_area_checked`, `stream_mask`, `original_strahler_order`,
  `catchment_labels`: same dtype, nodata value, georeferencing, nodata mask and
  bits;
* `stream_tree.dat`, `stream_coordinates.dat`, `streams.shp`, `streams.shx`:
  byte-identical; `streams.dbf` byte-identical after its date bytes;
* the four COGs: `cog_compare.py` (full resolution and every overview level
  bit for bit, rio-cogeo validity, creation profile);
* `subcatchments`, `streams`, `outlets` GeoParquet and `qa.json`:
  `polygonize_parity.compare` (canonical `normalize().equals_exact(0.0)`
  polygons, attributes, dtypes, Arrow schema, CRS, `qa.json` byte for byte).

| case | cells | links / catchments | mode | result |
|---|---:|---:|---|---|
| Logan, 0.05 sq mi, checked | 1.6 M | 5,019 / 4,984 | in-memory | all gates pass |
| Logan, 0.05 sq mi, checked, parent + subject AOI | 1.6 M | 5,019 / 4,984 | in-memory | all gates pass |
| Logan, 0.05 sq mi, `-nc` | 1.6 M | 5,296 / 5,253 | in-memory | all gates pass |
| Logan, 0.05 sq mi, `-nc`, AOI | 1.6 M | 5,296 / 5,253 | in-memory | all gates pass |
| Spring Creek, 1 sq mi (contract default), AOI | 55.5 M | 26 / 26 | in-memory | all gates pass |
| Spring Creek, 0.05 sq mi, `-nc` | 55.5 M | 1,276 / 1,276 | in-memory | all gates pass |
| Spring Creek, 0.05 sq mi, `-nc`, AOI | 55.5 M | 1,276 / 1,276 | tiled, `--max-memory 2G` | all gates pass |
| Spring Creek, 0.05 sq mi, checked, AOI | 55.5 M | 1,016 / 1,016 | in-memory | all gates pass |

Notes, the same in every case:

* **`d8_slope` sign of zero.** On flat cells C++ D8FlowDir under MPI writes
  `-0.0` or `0.0` nondeterministically. Two C++ runs at 8 ranks on the same
  `filled_dem.tif` differ in 384,536 Spring Creek cells (0 to 21 on Logan),
  only in the sign of a zero. taudem-fast is value-equal to every C++ run and
  bit-equal to some (Logan: 0 cells against one of three C++ runs). The
  harness counts these cells as a note; any other bit difference fails.
* **`streams.dbf` end marker.** TauDEM 5.3.7's bundled GDAL 2.1 writes no
  `0x1A` end-of-file byte; taudem-fast writes it (as shapelib and current GDAL
  do). The records and field descriptors are byte-identical.
* `streams.geoparquet`'s PROJJSON text differs from GeoPandas' only in
  `/base_crs/remarks`; the CRS compares equal (WP-D3).

The tiled mode's products are byte-identical to the in-memory ones (Logan at
tiles of 64, 100 and auto, checked and `-nc`, with AOIs; Spring Creek at 2G;
ELC at 8G), and `cargo test --test delineate` checks it on a synthetic DEM at
two tile sizes, together with equality to the separate commands' rasters.

The threshold conversion equals fim-commander's text: Spring Creek (metres)
`287776.45670400013`, ELC (US survey feet) `3097587.609612389`. ELC needed
rasterio's US survey foot (PROJ's 0.30480060960121924); the CRS's WKT has it
rounded to 0.304800609601219, which first gave `3097587.6096123946` (the same
Float32 cutoff, but not the same text). `cog::linear_unit_metres` now snaps the
rounded value to PROJ's, which also makes the COG area factor fim-commander's
exactly (the ELC COGs were and remain identical).

## Time

Wall seconds, best of the runs shown; legacy includes `mpiexec` launches.
The machine was shared and its load varied (the same C++ chain on Spring
Creek took 226 to 334 s).

| case | legacy: C++ chain + Python | `delineate` | speedup |
|---|---:|---:|---:|
| Logan 0.05 sq mi | 17.1 (Python 15.2) | 0.44 | 39x |
| Spring Creek 1 sq mi, AOI | 225.7 | 5.7 (runs 8.2, 9.6, 5.7) | 40x |
| Spring Creek 0.05 sq mi, `-nc`, in-memory | 519.0 | 11.1 | 47x |
| Spring Creek 0.05 sq mi, `-nc`, AOI, tiled 2G | 306.0 | 6.5 | 47x |
| Spring Creek 0.05 sq mi, checked, AOI, in-memory | 281.9 | 6.7 | 42x |
| ELC 1 sq mi, in-memory | not run (see below) | 113.0 | |
| ELC 1 sq mi, tiled 8G | not run | 217.0 | |

Legacy breakdown, Spring Creek 1 sq mi: pitremove 23.5, d8flowdir 171.7,
aread8 (twice) 6.0, threshold 1.0, streamnet 2.8, `read_taudem_outputs` 7.1,
`write_delineation_artifacts` 13.4. At 0.05 sq mi `read_taudem_outputs`
grows to 128-237 s (`shapes()` + `dissolve()` of 1,276 catchments).

`delineate` stages, Spring Creek 1 sq mi in memory with
`--write-native-rasters` (background writes overlap the stages after them):

| stage | s | heap peak MiB |
|---|---:|---:|
| read_dem | 0.13 | 217 |
| pitremove | 0.45 | 348 |
| retain_filled (valid bits, LZ4 bands) | 0.09 | 396 |
| d8flowdir.steep | 0.21 | 489 |
| write.native.d8_slope.tif | 0.94 | 531 |
| d8flowdir.flats | 0.27 | 592 |
| aread8 (dual) | 0.33 | 548 |
| threshold + stream samples | 0.10 | 446 |
| streamnet (8 emulated ranks) | 0.80 | 942 |
| write.streams (shapefile, tree, coords) | 0.06 | 817 |
| polygonize | 0.16 | 930 |
| write.vectors (3 GeoParquet + qa.json) | 0.08 | 501 |
| background: filled_dem COG / native | 1.60 / 0.58 | |
| background: flow_direction COG / d8 native | 1.22 / 0.31 | |
| background: flow_accumulation / edge COGs | 1.85 / 1.74 | |
| background: area, stream mask, order, labels natives | 0.44 / 0.16 / 0.34 / 0.28 | |

ELC (35,999 x 31,635 = 1.14 billion cells, 3 ft US, 79% flat), 1 sq mi, 99
links, no native rasters:

| stage | in-memory s | tiled 8G s |
|---|---:|---:|
| read_dem + pitremove | 7.3 | Pass A 12.7 |
| d8flowdir (steep + flats) | 25.4 | Pass B 26.0 + Pass C 31.7 |
| aread8 (dual) | 11.5 | Pass D 7.0 + solve 0.6 + Pass E 14.7 |
| COG writers after the last pass | (overlapped) | 89.7 |
| threshold + samples | 2.1 | (in Pass E) |
| streamnet | 17.2 | 21.6 |
| polygonize + vectors | 3.3 | 5.0 |
| COGs (background): filled, direction, area, edge | 16.8, 24.9, 23.9, 14.4 | |
| **total** | **113.0** | **217.0** |

For scale, on the same machine the same day `pipeline --cog-dir` (no
StreamNet or vectors) took 106 s in memory and 143 s tiled at 8G. A legacy
run on ELC was not attempted: C++ D8FlowDir alone took 1,283 s on the
601 M-cell Middle Guadalupe (PR #676), and `read_taudem_outputs` holds
several full Float32 and Int32 grids in NumPy (> 30 GB here).

## Memory

Peak working set (receipt `memory.process_peak_bytes`):

| case | mode | peak | bytes per cell |
|---|---|---:|---:|
| Spring Creek | in-memory | 0.86 GiB | 16.6 (COG writer rows dominate at this size) |
| Spring Creek | tiled 2G | 1.00 GiB | |
| ELC | in-memory | 12.2 GiB | 11.5 |
| ELC | tiled 8G | 7.2 GiB | 6.8 |

In memory the peak is StreamNet (directions, stream mask, labels, order,
plus the primary area still being written as COGs). Flat routing peaks at
about 10 bytes per cell (ELC 10.9 GB heap). The filled grid kept for
StreamNet's elevations takes 1.2 (Spring Creek) to 0.25 (ELC) bytes per cell
LZ4-compressed.

Tiled, the pipeline itself stays within `--max-memory`; StreamNet and the
polygonizer are still whole-grid (WP-D7B), so this mode keeps the D8 codes,
stream mask and valid/edge bits as grids (2.25 bytes per cell, charged to
the budget), and StreamNet adds labels and order (6 bytes per cell) after
the pipeline: ELC peaked at 9.0 GB heap in StreamNet against 5.8 GB in the
pipeline. The filled tiles that wait for Pass E live in a separate store
with a 64 MiB RAM budget that spills to `--scratch-dir`; in the pipeline's
own cache they displaced the layers its passes reuse and ELC took 445 s
instead of 217 s.

Writing the in-memory products concurrently (one thread each) made Spring
Creek 4.9 s instead of 5.5 s but ELC 221 s instead of 113 s (the COG writers
and the StreamNet/polygonize stages competed for the Rayon pool and memory
bandwidth); they are now written in order on one background thread per
overlap.

## Reproduce

```powershell
uv venv venv --python 3.12
uv pip install --python venv/Scripts/python.exe geopandas==1.2.0 numpy==2.4.4 pandas==2.3.3 pyarrow==25.0.1 pyogrio==0.13.0 pyproj==3.8.0 rasterio==1.5.2 shapely==2.1.2 rio-cogeo psutil
$py = "venv/Scripts/python.exe"
$a = "--rs rust/target/release/taudem-fast.exe --fim-delineate <fim-commander>/src/fim_commander/methods/rog/delineate.py --work <scratch>"
& $py bench/delineate_e2e.py $a testdata <TauDEM-Test-Data>
& $py bench/delineate_e2e.py $a --stages --repeat 3 --rs-arg=--mode --rs-arg=in-memory case --dem springcreek.tif --name sc1 --stream-area-sqmi 1 --aoi
& $py bench/delineate_e2e.py $a --rs-arg=--mode --rs-arg=tiled --rs-arg=--max-memory --rs-arg=2G case --dem springcreek.tif --name sc005 --stream-area-sqmi 0.05 --no-edge-check --aoi
```

`--legacy rs` replaces the C++ chain with the separate taudem-fast commands
(no MPI needed). `--cpp-dir` and `MPIEXEC` locate C++ TauDEM and `mpiexec`.
