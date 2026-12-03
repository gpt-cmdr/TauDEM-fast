# taudem-fast vs WhiteboxTools on real LiDAR terrains, December 2026

Measured 2026-12-03 on one Windows workstation. The question is how taudem-fast
compares with [WhiteboxTools](https://www.whiteboxgeo.com/), the other widely
used hydrology toolkit written in Rust: how fast each is, and whether
WhiteboxTools produces the same results as TauDEM. Short answers:

- **Speed:** taudem-fast ran the fill → D8 → accumulation chain 3.6 to 10.5 times
  faster than WhiteboxTools, with 2 to 4 times less memory.
- **Output:** WhiteboxTools does not reproduce TauDEM. taudem-fast matches C++
  TauDEM cell for cell (see [`clb-t3-real-lidar-2026-11.md`](clb-t3-real-lidar-2026-11.md)).
  WhiteboxTools differs in how it fills at the raster edge, how it routes flats,
  how it breaks ties between equally steep neighbours, and in its flow
  accumulation. Its streams follow TauDEM's on steep terrain and depart widely on
  flat terrain.

WhiteboxTools is a broader toolkit, and neither set of answers is wrong: they
come from different, defensible conventions. taudem-fast exists for workflows
that need TauDEM's answers. HEC-HMS uses TauDEM, and the RAS and HMS Commander
delineation workflows reproduce its results.

## Setup

- **Machine:** Intel Core i9-11900KF (8 cores, no SMT), 64 GB RAM, Windows 11 Pro.
  Inputs and outputs on the local SSD (C:). Each terrain was copied locally and
  read once before timing.
- **taudem-fast** 0.1.1 from PyPI (`pip install taudem-fast`), 8 threads:
  `taudem-fast pipeline -z dem -fel -p -sd8 -ad8 --mode in-memory`.
- **WhiteboxTools** 2.4.0 (the binary from the `whitebox` Python package), all
  cores, run as its standard D8 workflow:
  `FillDepressions --fix_flats` → `D8Pointer` → `D8FlowAccumulation --pntr --out_type=cells`.
  `--fix_flats` is needed because `D8Pointer` gives flat cells no direction.
- **Harness:** [`bench/whitebox_bench.py`](../whitebox_bench.py) for timing and
  [`bench/whitebox_compare.py`](../whitebox_compare.py) for the output
  comparison. Wall time includes process launch. Peak is the highest sampled
  resident memory of the process tree. Three repeats per tool (one for Lake
  Maurepas), median shown.

The two chains do not do identical I/O work. taudem-fast also writes the slope
grid (`sd8`) and writes DEFLATE-compressed float32 GeoTIFFs. WhiteboxTools writes
uncompressed files and stores the filled DEM as float64: 4.9 GB for Lake
Maurepas, against 0.19 GB for taudem-fast's. Both differences favour
WhiteboxTools' times.

## Terrains

The same real terrains as the C++ comparison. "Flat" is the share of valid cells
with no strictly lower neighbour after filling.

| Terrain | Cells | Valid cells | Flat | Elevation step |
|---|---|---|---|---|
| Muncie (HEC-RAS example), 5 ft | 35.8 M | 35.6 M | 73.0% | 1/32 ft |
| Spring Creek, Springfield IL, 3 m | 55.5 M | 31.7 M | 12.7% | none (not stepped) |
| RAS 7.0 template mosaic, 3 m | 83.2 M | 73.4 M | 16.8% | 1/32 unit |
| Lake Maurepas (FEMA eBFE), 9.84 ft | 608.1 M | 373.5 M | 48.4% | 1/32 ft |

## Time and memory

| Terrain | taudem-fast wall | taudem-fast peak | WhiteboxTools wall | Fill / pointer / accumulation | WhiteboxTools peak | taudem-fast faster by |
|---|---|---|---|---|---|---|
| Muncie | 1.77 s | 0.36 GiB | 17.47 s | 14.96 / 0.74 / 1.72 s | 1.60 GiB | **9.9×** |
| Spring Creek | 2.08 s | 0.49 GiB | 7.48 s | 4.52 / 1.06 / 2.01 s | 0.96 GiB | **3.6×** |
| RAS 7.0 mosaic | 3.88 s | 0.75 GiB | 18.26 s | 12.51 / 1.68 / 3.75 s | 1.73 GiB | **4.7×** |
| Lake Maurepas | 35.24 s | 5.18 GiB | 370.11 s | 333.42 / 11.92 / 24.77 s | 12.46 GiB | **10.5×** |

Ranges over the three repeats: taudem-fast 1.70–1.89, 2.06–2.10 and 3.76–3.99 s;
WhiteboxTools 17.02–17.53, 7.45–8.91 and 16.75–18.87 s.

WhiteboxTools spends most of its time in `FillDepressions`, and most of the
difference between terrains comes from flats: on the two flat terrains (Muncie
and Lake Maurepas) taudem-fast is about 10 times faster, and on the two steeper
ones about 4 times. Plain filling without `--fix_flats` took 10.1, 4.1, 8.5 and
268 s.

For scale, C++ TauDEM took 1,951 s on Muncie, 280 s on Spring Creek and 1,036 s on
the RAS 7.0 mosaic, and did not finish Lake Maurepas in 3 hours, on a 6-core
machine of the same CPU generation, where taudem-fast took 1.85, 2.53, 4.60 and
31.4 s ([C++ results](clb-t3-real-lidar-2026-11.md)). WhiteboxTools is much
faster than C++ TauDEM, but it does not produce TauDEM's results.

## Do the outputs match TauDEM?

taudem-fast's outputs are identical to C++ TauDEM's on all four terrains, so they
stand in for TauDEM below.

| | Muncie | Spring Creek | RAS 7.0 mosaic | Lake Maurepas |
|---|---|---|---|---|
| **Fill:** cells identical | 86.7% | 99.8% | 97.4% | 88.3% |
| Fill: cells WhiteboxTools filled higher (never lower) | 4.7 M | 64 K | 1.9 M | 43.7 M |
| Fill: largest difference (DEM vertical units) | 35.1 ft | 11.2 | 49.3 | 11.3 ft |
| **Directions:** all cells agree | 49.1% | 93.5% | 88.9% | 49.8% |
| Directions: sloping cells agree | 81.4% | 98.8% | 95.8% | 68.2% |
| Directions: sloping cells with tied steepest neighbours | 22.8% | 2.4% | 6.4% | 12.9% |
| Directions: sloping, same fill, no tie | 99.25% | 99.98% | 99.91% | 73.4% |
| Directions: flat cells agree | 37.1% | 56.9% | 54.4% | 30.1% |
| `--fix_flats`: cells raised / largest raise | 76% / 0.69 ft | 13% / 0.007 | 18% / 0.045 | 69% / 9.57 ft |
| **Accumulation:** cells identical (TauDEM unchecked, `-nc`) | 24.3% | 91.3% | 74.5% | 38.5% |
| Streams at 1 km²: TauDEM stream cells within 1 cell of a WhiteboxTools stream | 17.8% | 82.8% | 78.8% | 40.6% |
| … within 3 cells | 36.4% | 90.3% | 86.8% | 57.9% |
| … within 10 cells | 66.4% | 97.7% | 94.2% | 76.8% |

### Why they differ

1. **Filling at the edges.** TauDEM treats every cell on the raster edge, or next
   to nodata, as an outlet: water there can leave. WhiteboxTools'
   `FillDepressions` raised flats and depressions that touch the edge to an
   interior spill level instead. In Muncie's top-left corner, for example, a
   flat at 939.66 ft that TauDEM leaves alone is raised to 941.63 ft. WhiteboxTools
   never filled a cell lower than TauDEM. Cells it fills higher then drain to
   different outlets, so its largest drainage areas are larger: Muncie's largest
   is 23.8 M cells in WhiteboxTools against 12.4 M in TauDEM.
2. **Flat routing.** TauDEM routes flats with Garbrecht and Martz (1997): flow
   moves toward lower ground and away from higher ground at the same time.
   WhiteboxTools' `--fix_flats` adds a small gradient toward the outlet only.
   The two place flow paths differently across a flat; they agree on 30–57% of
   flat cells.
3. **The `--fix_flats` gradient changes real elevations.** The increments add up
   across wide flats. On Lake Maurepas they raised 69% of cells, 42% by more than
   half a foot and some by 9.6 ft, on a DEM whose elevations step by 1/32 ft. That
   raised surface reroutes flow on the sloping cells around the flats. It is
   why only 73% of Maurepas's unambiguous sloping cells agree, against
   99.25–99.98% on the other terrains.
4. **Ties.** LiDAR elevations are often stored in steps of 1/32 of a unit (three of these four DEMs are), so two
   neighbours are often exactly equally steep: up to 23% of sloping cells here.
   TauDEM and WhiteboxTools pick different neighbours in a tie.
5. **Edge contamination.** TauDEM's default AreaD8 marks cells whose drainage
   area may extend past the DEM's edge as nodata (87 K to 354 K cells here).
   WhiteboxTools has no such check. The accumulation and stream rows above
   compare against TauDEM's unchecked area so that this does not count as a
   difference.

On steep, well-defined terrain (Spring Creek) the two tools agree closely. On
flat floodplain and coastal terrain, which is where most HEC-RAS and HEC-HMS
models are built, they produce materially different stream networks.

## Reproduce

```bash
pip install taudem-fast whitebox numpy rasterio psutil
python -c "import whitebox"   # the package fetches the WhiteboxTools binary on first use
python bench/whitebox_bench.py WORK muncie=Terrain.muncie_clip.tif ...
python bench/whitebox_compare.py WORK/muncie ...
```

Terrain paths are listed in [`docs/rust-port/TERRAINS.md`](../../docs/rust-port/TERRAINS.md).
