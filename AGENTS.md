# TauDEM-fast Agent Contract

This file is the shared instruction contract for coding agents in this
repository. Codex reads it directly; Claude Code loads it through
[CLAUDE.md](CLAUDE.md). Read [README.md](README.md) and the
[command reference](rust/README.md) before changing code.

## What this repository is

A GPL-3.0 fork of [TauDEM](https://github.com/dtarb/TauDEM) with a Rust engine,
published as `taudem-fast`.

- `rust/`: the engine (crate `taudem-fast`, library `taudem_fast`, executable
  `taudem-fast`). It ports `pitremove`, `d8flowdir`, `aread8`, `threshold`,
  `streamnet`, `dinfflowdir`, `areadinf` and `dinfdistdown`, and adds
  `pipeline`, `delineate`, `polygonize` and `edge-qa`. One multithreaded process, no MPI, no GDAL.
- `src/`: upstream C++ TauDEM, kept buildable as the reference implementation
  (`cmake -S src -B build && cmake --build build -j`). Do not change its
  algorithms here; upstream fixes belong in `dtarb/TauDEM`.
- `bench/`: the parity and benchmark harness and its committed reports
  (`bench/results/`). Test data and scratch outputs live outside the repo.
- `python/taudem_fast/` and `scripts/release/build-wheels.py`: the PyPI
  package, which wraps the verified release executables unchanged.
- `docs/rust-port/`: port scope, streaming design and terrain notes.
  `docs/releasing.md`: the release procedure.

Every other TauDEM tool (gridnet, moveoutletstostrm, peukerdouglas,
dropanalysis, d8hdisttostrm, twi, ...) exists only in C++. Unported options
are refused, not approximated: `aread8 -o`/`-wg`, `areadinf -o`,
`d8flowdir -sfdr`, `streamnet -o`/`-netlyr`.

## Skills

Read the skill that matches the task before acting:

- [.claude/skills/taudem-fast/SKILL.md](.claude/skills/taudem-fast/SKILL.md):
  install and run taudem-fast correctly (commands, C++ flag mapping, memory
  modes, rank emulation, receipts, what it does not do).
- [.claude/skills/taudem-fast-validation/SKILL.md](.claude/skills/taudem-fast-validation/SKILL.md):
  validate taudem-fast outputs against C++ TauDEM, from a one-DEM spot check
  to the full TauDEM-Test-Data parity run, and report the evidence.

Both skills are canonical here. ras-commander and hms-commander ship
identical copies in `.claude/skills/taudem-fast/` and
`.claude/skills/taudem-fast-validation/` for agents working through
`RasTauDem` and `HmsTauDEM`; the published Commander agent plugin includes
them once, from ras-commander. When behavior changes, update the skill here
first and copy it to both.

## Rules that protect correctness

- **C++ TauDEM is the specification.** A ported tool must give the same
  result as C++ TauDEM on the same inputs: identical raster samples, nodata
  masks, data types, geotransform and CRS; byte-identical `tree.dat` and
  `coord.dat`; the same StreamNet links, attributes and feature order. A
  change that alters any output needs a parity run against C++ (see the
  validation skill) and an entry in CHANGELOG.md, never just updated
  expectations.
- **Refuse, never approximate.** An option the port does not implement is an
  error that names the option. Do not silently ignore flags, fall back to a
  different algorithm, or write a partial output.
- **Known differences are documented, not tolerated ad hoc.** The accepted
  ones are listed in the validation skill (sign of zero on flat D8 slopes
  under C++ MPI, the DBF end-of-file byte, CRS text without a semantic change,
  `--exact-area` rounding above 2^24 cells, and for taudem-fast 0.1.1 and
  earlier only, DBF `Slope` values 1e-12 apart). The skill's table is the
  complete list. Anything else is a defect.
- **Rank emulation is part of the contract.** C++ StreamNet's link numbering
  and record order depend on the MPI rank count. `--emulate-ranks N`
  reproduces an `mpiexec -n N` run; keep that behavior when touching
  `streamnet`.
- **Tiled and in-memory runs must match.** `--mode tiled` must give the same
  products as in-memory runs (byte-identical COGs, GeoParquet and QA JSON in
  the reported checks). Every allocation that scales with the raster goes
  through the memory budget.
- **Never guess a CRS, unit or nodata value.** Carry the input's metadata
  through; report it when it is missing.

## Working conventions

- Toolchain: Rust 1.99.1 with `Cargo.lock` (`--locked`).
- Before proposing a change, from `rust/`:
  - `cargo fmt --check`
  - `cargo clippy --all-targets --locked -- -D warnings`
  - `cargo test --release --locked`
  - and, for any change to a ported tool's output, the parity run in the
    validation skill (at least the affected `--tags` with `--rtol 0`).
- Tests use small fixtures or synthetic DEMs (`bench/make_dem.py`). Real
  terrains are read from paths in environment variables and skipped when
  unset. Name only public data (TauDEM-Test-Data, HEC-RAS examples, public
  agency DEMs); never commit client data, client paths or credentials.
- Write docs for an engineer who uses TauDEM: plain language, exact terms,
  numbers with their units. Update README.md, rust/README.md and CHANGELOG.md
  with every behavior change, and add a `bench/results/` report for new
  parity or performance claims.
- Thread tuning (`RAYON_NUM_THREADS`): on 8+ core hosts, `RAYON_NUM_THREADS=6`
  is typically the best single-job balance of speed and parallel efficiency
  (`88%–91%` of 8-thread fused-pipeline speed at `65%–83%` efficiency on
  `36 M–608 M` LiDAR DEMs, flat fused-pipeline peak RAM); as a practical
  heuristic (concurrent batches were not directly benchmarked),
  `RAYON_NUM_THREADS=4` is typically preferred for concurrent multi-terrain
  batches or `< 5 M`-cell DEMs. Treat this as typical, not universal
  (`bench/results/2026-12-04-thread-scaling.md`).

## CI and releases

- CI and release jobs run on standard GitHub-hosted runners (`ubuntu-latest`,
  `windows-latest`), which are free while this repository is public. The job
  that builds the shipped Linux binary is pinned to `ubuntu-24.04`. Do not use
  larger (billed) runners. The release `publish`, `crates`, and `pypi` jobs
  must stay GitHub-hosted: they keep the `contents: write`,
  `CARGO_REGISTRY_TOKEN`, and `PYPI_API_TOKEN` credentials away from shared
  runners. `test.yml` is upstream's Docker workflow; it triggers only on
  upstream's `Develop` branch and never runs in this fork.
- Releases follow [docs/releasing.md](docs/releasing.md): bump
  `rust/Cargo.toml`, tag `vX.Y.Z`, let `release.yml` build and draft the
  release, smoke test against the previous release, publish, then build and
  upload the PyPI wheels from the published assets. Do not rebuild binaries
  for PyPI.

## Consumers

- ras-commander (`RasTauDem`) and hms-commander (`HmsTauDEM`) run taudem-fast
  by default (`engine="auto"`) and depend on the `taudem-fast` PyPI package on
  Windows x64 and Linux x86_64. They locate the executable from the package's
  install record and run it as a separate process. They pass only options
  this port supports and route everything else to C++ TauDEM, so a new
  supported option or tool needs a matching change there.
- fim-commander runs `taudem-fast delineate` from the Linux release archive.
  Its outputs (COG, GeoParquet, QA JSON) are a contract: change them only
  with a matching fim-commander change.
- Licensing: GPL-3.0-only. Consumers never import, link or vendor this code;
  they run the executable.
