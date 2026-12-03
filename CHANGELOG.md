# Changelog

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
