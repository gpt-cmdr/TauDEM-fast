# Changelog

## Unreleased

No change to any output.

- Document TauDEM behaviors that taudem-fast shares with C++
  (`docs/upstream-behavior.md`): D-infinity contributing area is not conserved
  (up to 5.2% over a 1,000,000-cell straight path towards W; 0 towards E and
  S), and C++ `inundepth` gives no depth when the forecast flow equals a
  rating-table flow (`bench/inundepth_boundary.py`).
- Add invariant tests: no routing cycle or silent nodata on flat-heavy
  terrain, and the D-infinity area losses above.
- Fix documentation that described options which were never built
  (`--compat-flats`, `--compat-f32`, `--out-f64` and others), mark the
  delineation design as implemented, list `pipeline --dinf` in the command
  reference, and correct `--help`, which said D-infinity runs only in memory.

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
