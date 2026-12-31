# Changelog

## Unreleased

- `taudem-fast.exe` in the Windows zip and wheel is signed by CLB Engineering Corporation.
- Fix areas on a DEM whose projection does not preserve area. `delineate`,
  `polygonize` and `pipeline --cog-dir` took a cell's planar area as its area on
  the ground. In Web Mercator (EPSG:3857) their square miles were 1.3 times too
  large at 29 degrees of latitude, 2.2 times at 48 and 5.6 times at 65, and
  `delineate --stream-area-sqmi` started streams at an area too small by the
  same factor. **Every release up to 0.1.2 does this (0.1.0, 0.1.1 and 0.1.2).**
  The commands now measure planar against ground area at the grid's corners, edge
  midpoints and centre, and stop with `CRS_OR_UNITS_UNVERIFIED` where they differ
  by more than 2%. If you used one of those releases on such a DEM, reproject the
  DEM and run it again. State Plane, UTM and equal-area DEMs in their areas of use
  were right, and their output is unchanged. `docs/upstream-behavior.md` names
  other projections that are affected.
- `areadinf`, `pipeline --dinf` and `streamnet` warn on stderr on such a DEM and
  keep C++ TauDEM's planar values. `--geodesic-area` is refused there. Runs that
  write no area from the cell size are not checked and print nothing: `-wg`,
  whose weights replace the cell size, and `pipeline --dinf` without `-sca` or
  `--sca-nc`.
- `pipeline --cell-area-sqft` is still used as given. It warns on a geographic
  DEM, and on a DEM that fails the check above if the given area is more than 2%
  off the true area of any cell. On every other DEM any value is used without a
  message, also one that is not the area of the DEM's cells.
- `pipeline --cog-dir`, and `pipeline --dinf --geodesic-area` with `-sca` or
  `--sca-nc`, report a CRS they cannot use before they compute or write anything.
  In memory `--cog-dir` did so at the end, after writing other outputs.
- In the library, `cog::checked_cell_area_sqft` gives the cell area after this
  check, and `areal_scale::require_area_true` is the check. `cog::cell_area_sqft`
  is unchanged but deprecated: it gives the area on the map.
- terrio moves to the CLB fork's `main` at `2e4bfa30` (still `0.15.0`; adds
  opengeos/terrio main `24ced228` and a geometry-validation fix). No source
  change and no dependency change besides terrio and terrio-crs themselves.
  Outputs are unchanged: every TauDEM-Test-Data parity output and every
  `streamnet`/`delineate` output decodes equal to the `e1550cef` build (and is
  byte-identical too). `licenses/taudem-fast-terrio/NOTICE` is the fork's root
  `NOTICE` at `2e4bfa30`, which adds a SciPy notice for code taudem-fast does
  not compile.
- terrio is now the CLB fork's `0.15.0` (commit `e1550cef`, synced with
  opengeos/terrio 0.15), taken as a git dependency in place of crates.io
  `taudem-fast-terrio` `0.10.1` (fork commit `a2bc9985`). No source change was
  needed. Outputs are unchanged: every TauDEM-Test-Data parity output and every
  raster, `.dat`, shapefile and `qa.json` of `streamnet` and `delineate` runs is
  byte-identical to the old build, and GeoParquet tables and metadata are equal
  (only the footer's `parquet-rs` version differs). The dependency graph drops
  from about 160 to about 95 compiled crates (no Whitebox `wb*`, `geo`, `rstar`,
  `spade`, `jxl-*` or `jpeg-encoder`); Arrow/Parquet are `60.2.0` and Brotli
  `9.1.6`. `THIRD_PARTY_NOTICES.md` and the bundled notices follow. While the
  git dependency stands, the release workflow skips the crates.io publish of
  `taudem-fast` (see `docs/releasing.md`).
- `dinfdistdown` now runs tiled: `--mode tiled`, and `--mode auto` (the
  default) when the in-memory estimate exceeds `--max-memory` or the raster has
  more than 2^32 - 1 cells. Earlier versions refused such rasters. Inputs,
  states and results are tiles in a cache bounded by the budget that spills
  to `--scratch-dir`. Output is bit-identical to the in-memory run for all 12
  `-m` combinations, with and without `-nc` and `-wg`, at every tile size and
  thread count, and angles that contain a cycle give the same error before any
  output is written. `--tile-size` and `--scratch-dir` are accepted. In-memory
  output is unchanged. On a 100-million-cell synthetic DEM, `-m ave v` peaked
  at 327 MiB under `--max-memory 512M` against 2,189 MiB in memory, in 2.0 times
  the in-memory time at 8 threads
  (`bench/results/dinfdistdown-tiled-2026-12.md`).
- Warn on stderr when `areadinf`, `pipeline --dinf` or `streamnet` runs on a
  geographic CRS, where C++ TauDEM's areas are wrong: 0.709 times the true
  specific catchment area for flow to the south at 45 degrees N, and up to 10%
  off in StreamNet on a grid covering 10 degrees of latitude. `pipeline
  --cell-area-sqft` warns there too. Default output is unchanged and the exit
  code stays 0.
- Add `--geodesic-area` to those commands: areas come from each cell's true size
  on the WGS84 ellipsoid, in memory and tiled. It changes nothing on a projected
  CRS that preserves area. It is not a TauDEM result. See
  [TauDEM behavior](docs/upstream-behavior.md).
- Fix a hang with growing memory in `delineate` and `pipeline --cog-dir` when the
  CRS's WKT closes a bracket with the other kind, as in `PROJCS["x",)]`. Such
  WKT now counts as unreadable. Bound CRSs and the `PROJECTEDCRS` keyword are
  read.
- Fix routing cycles on flats more than 2^24 (16,777,216) levels deep.
  `d8flowdir`, `dinfflowdir` and the commands that include them kept the levels
  of one flat pass as Float32 elevations for the next, so neighboring levels
  above 2^24 became equal and cells drained to each other with exit code 0.
  Levels are now exact up to 2,130,706,431 in the same 4 bytes per cell, in
  memory and tiled; a higher level is an error. Tiled D8 no longer stops at
  2^24 with advice to use `--mode in-memory`, which had the fault. Output on
  flats below 2^24 levels is unchanged
  (`bench/results/flat-level-cycles-2026-12.md`).
- `aread8`, `areadinf`, `pipeline` and `delineate` now stop with an error when
  the flow directions contain a cycle, in memory and tiled. C++ TauDEM and
  earlier versions wrote nodata on the cycle (for D-infinity, also downstream
  of it) and exited 0. The message gives the number of cells and the first
  one's column and row. In the library, `try_area_d8`, `try_area_d8_dual`,
  `try_area_dinf` and `try_area_dinf_dual` return this error. The tiled
  kernels return it too; `AreaOptions::allow_cycles` restores C++'s result
  for tiled AreaD8.
- `dinfdistdown` now stops with an error, before writing `-dd`, when the flow
  angles contain a cycle that does not pass through a stream cell. C++ TauDEM
  and earlier versions wrote nodata on the cycle and on every cell draining
  into it, and exited 0. The message gives the number of those cells and the
  first one's column and row. Paths that leave the grid or never meet the
  stream still give nodata without an error, and results without a cycle are
  unchanged. In the library, `distdown::try_dinf_dist_down` and
  `try_dinf_dist_down_sequential` return the new `FlowCycle::DinfDistDown`.
- Document the D-infinity contributing-area loss shared by taudem-fast
  and C++ TauDEM. In the straight-path tests, loss reached 5.2% over
  1,000,000 cells towards W, with zero loss towards E and S.
- Document when C++ `inundepth` can give no depth for a forecast equal
  to a rating-table flow. The result depends on the row and Float32
  rounding. InunDepth remains a C++-only command.
- Add D8 flat-routing and D-infinity accumulation tests, and correct
  the documented CLI flags and execution modes. See
  [TauDEM behavior](docs/upstream-behavior.md).

- `dinfdistdown` now runs in parallel on the rayon pool (`RAYON_NUM_THREADS`),
  without global steps: a cell is computed as soon as the last cell it drains
  to is done, and busy threads hand work to idle ones. Results are
  bit-identical to the single-queue driver, kept as
  `dinf_dist_down_sequential`, at any thread count, and to C++ TauDEM 5.5.0
  (1,869 comparisons on 7 DEMs of 1.6 M to 233.7 M cells, every `-m`
  combination with and without `-nc` and `-wg`). HAND on a 100 M-cell 1 m DEM
  computes in 0.53 s on 16 threads (Apple M3 Max) against 4.51 s for C++ at 16
  MPI ranks (`bench/results/dinfdistdown-parallel-2026-12.md`). On one thread
  it is also about 2.5 times faster than the previous driver (10.5 s against
  26.7 s on 116.9 M cells, x86). The memory estimate rises from 18-30 to 26-42
  bytes per cell. Contributed by Housem Daaji.
- Add `dinfdistdown`, a port of TauDEM's DinfDistDown: distance down to the
  stream along D-infinity flow paths, with `-m ave|max|min h|v|p|s`, `-wg` and
  `-nc`. `-m ave v` gives Height Above Nearest Drainage (HAND). It runs in
  memory and matches C++ TauDEM 5.5.0 bit for bit on Logan and a flat 1 m
  USGS 3DEP window for all 24 method, statistic and edge-check combinations,
  with and without weights, against C++ at 1 and 4 MPI ranks
  (`bench/results/dinfdistdown-hand-2026-12.md`). Contributed by Housem
  Daaji ([@housemdaaji](https://github.com/housemdaaji)) in #13.
- Fix wrong output grids for GeoTIFFs georeferenced by a file beside them
  (#14). Every command read only the geotransform in the TIFF tags, so a DEM
  with a `.tfw` world file or a geotransform in `.aux.xml` (GDAL's
  `PROFILE=BASELINE`) was processed as 1 x 1 cells at the origin, with exit
  code 0. Raster inputs now take the geotransform from where GDAL, and so C++
  TauDEM, takes it: `.aux.xml`, then the TIFF tags, then the world file
  (`.tfw`, `.tifw` or `.wld`). A sidecar that is present but invalid, or a
  MapInfo `.tab` registration, is an error when nothing else gives the
  geotransform. An incomplete or unreadable `.aux.xml` is ignored when the
  tags hold a geotransform, as in GDAL. Outputs change for a GeoTIFF with
  geotransform tags only if its `.aux.xml` holds a different geotransform,
  which now wins as in GDAL. Parity with GDAL 3.12.1 and C++ TauDEM 5.3.7:
  `bench/results/external-georeferencing-2026-12.md`.

## v0.1.2

- Fix `streamnet` DBF numbers on Windows that differed from TauDEM 5.3.7 by
  one unit in the last decimal (#6, #7). 5.3.7 writes the DBF through GDAL 2.1,
  whose MSVCR120 runtime rounds to 17 significant digits before rounding to
  the field's decimals, so a value just below a decimal tie rounds up (Logan,
  threshold 200: 3 of 3,592 `Slope` values). taudem-fast now reproduces that
  runtime's arithmetic for every DBF real field, including how it rounds
  values exactly halfway between two 17-digit decimals.
  `bench/msvcr120_fixture.py` checks the formatter against the DLL. `tree.dat`
  and `coord.dat` keep their existing format, and output on other platforms
  is unchanged.
- Publish Rust crates to crates.io: package the pinned CLB `terrio` fork
  (`a2bc9985`) as `taudem-fast-terrio 0.10.1` (`MIT AND MPL-2.0 AND Apache-2.0`)
  and publish `taudem-fast 0.1.2` (`GPL-3.0-only`) with full crate metadata,
  upstream attribution, and `LICENSE`/`license.txt` bundled in the `.crate`
  archive (#11).
- Publish PyPI wheels: `pip install taudem-fast` installs the release
  executable for Windows x64 and Linux x86_64, and the `taudem_fast` Python
  package locates it (`find_taudem_fast_bin()`). `scripts/release/build-wheels.py`
  builds them from verified release assets (#4).
- Add the TauDEM-fast logo and link-preview card (`docs/assets/`) (#4).
- Add repository agent contract (`AGENTS.md`), canonical `taudem-fast` and
  `taudem-fast-validation` skills (#5, #9), WhiteboxTools comparison and
  algorithm notes (`docs/why-its-fast.md`) (#8), and the 1–8 thread scaling and
  peak-memory benchmark report and figures (#10).

See [the release notes](docs/release-notes/v0.1.2.md).

## v0.1.1

Release engineering only. The engine, command-line interface and outputs are
unchanged from v0.1.0.

- Build releases on CLB's self-hosted GitHub Actions runners: a `v*` tag
  builds the Windows x64 and static Linux x64 archives, the source archive and
  `SHA256SUMS`, and publishes them to a draft release.
- Run `cargo fmt`, `cargo clippy` and `cargo test` on Linux and Windows for
  each pull request and push to `main`.
- The tile-store stress test allows fixed allocator and thread-stack overhead
  in its working-set check; its heap check is unchanged.

See [the release notes](docs/release-notes/v0.1.1.md).

## v0.1.0

First public release of the Rust engine for Windows x64 and Linux x64.

- Use `taudem-fast` for the Cargo package and executable and `taudem_fast`
  for the Rust library.
- Port PitRemove, D8FlowDir, AreaD8, Threshold, StreamNet, DinfFlowDir, and
  AreaDinf. StreamNet can emulate MPI link numbering and record order.
- Add fused raster and delineation workflows, catchment polygonization, and
  edge-coverage QA. Delineation writes COG, GeoParquet, and JSON products.
- Add tiled execution with spill storage, a hard cap for delineation's
  post-Threshold memory estimate, profiling, and receipts with caller-supplied
  or computed SHA-256 input digests.
- Overlap tiled COG writing with vector work and reuse writer buffers while
  preserving the published product bytes in the tested cases.

See [the release notes](docs/release-notes/v0.1.0.md) for the parity and
benchmark evidence.
