# Building and verifying a TauDEM-fast release

## Primary path: the release workflow

`.github/workflows/release.yml` builds the release on standard GitHub-hosted
runners. It runs the same two scripts as the manual path below, with Rust
1.99.1 and `Cargo.lock`, from a clean checkout of the triggering commit:

- `linux` (`ubuntu-24.04`) runs `scripts/release/build-release.sh`. It produces the static
  `x86_64-unknown-linux-musl` archive and the corresponding-source archive.
- `windows` (`windows-latest`) runs `scripts/release/build-release.ps1` with PowerShell 7. It produces the
  `x86_64-pc-windows-msvc` zip with fixed entry timestamps. On a `v*` tag and on `main` it then signs
  `taudem-fast.exe` in the zip as CLB Engineering Corporation (Azure Artifact Signing, environment
  `signing`). The PyPI wheel takes its program from that zip. The manual path below does not sign.
- `assets` checks that a tag matches the `rust/Cargo.toml` version and writes
  `SHA256SUMS` in the same order as `build-release.ps1 -ChecksumsOnly`. It
  uploads the four files as the `release-assets` workflow artifact.
- `publish` runs only for a tag. It is the only job with a `contents: write`
  token. If the release exists, it uploads the four files and refuses to replace an asset that is already
  attached. Otherwise it creates a draft release with them.
- `crates` runs on `ubuntu-latest` inside the `crates-io` GitHub environment
  (keeping `CARGO_REGISTRY_TOKEN` off shared runners). If
  `CARGO_REGISTRY_TOKEN` is unset, it skips cleanly without failing. When set,
  it stages `taudem-fast-terrio` via `scripts/release/prepare-terrio-crate.py`
  from the pinned `CLB-Engineering-Corporation/terrio` commit, publishes it if
  that version is not already on crates.io, waits for index propagation, and
  publishes `taudem-fast`. While `rust/Cargo.toml` takes `terrio` as a git
  dependency (the CLB fork at a pinned commit), it publishes only
  `taudem-fast-terrio` and skips `taudem-fast`, because crates.io refuses git
  dependencies; a crates.io release of `taudem-fast` then needs
  `taudem-fast-terrio` repackaged from that commit and the dependency switched
  back. It can also be rerun on a tag via
  `gh workflow run release.yml --ref main -f tag=vX.Y.Z -f publish_crates=true`.
- `pypi` runs on `ubuntu-latest` inside the `pypi` GitHub environment (keeping
  `PYPI_API_TOKEN` off shared runners). If `PYPI_API_TOKEN` is
  unset, it skips cleanly without failing. When set, it wraps the verified
  release archives via `scripts/release/build-wheels.py`, runs
  `twine check --strict`, and uploads to PyPI (`--skip-existing`). It can be
  rerun on a tag once the token is configured via
  `gh workflow run release.yml --ref main -f tag=vX.Y.Z -f publish_pypi=true`.

To release, push the tag. The workflow builds, tests and packages, then
publishes. Review the draft, add the notes from `docs/release-notes/`, and
publish it.

```sh
git tag -a v0.2.0 -m "TauDEM-fast v0.2.0"
git push origin v0.2.0
```

For a dry run, start the workflow manually and leave `upload` off. It builds
from the selected branch and keeps the assets only as the `release-assets`
artifact. A pull request that changes `scripts/release/` or the workflow runs
the same dry run. Pull requests from forks do not run.

```sh
gh workflow run release.yml --ref main
gh run download <run-id> --name release-assets
```

To attach assets to an existing tag that has none yet, run the workflow on the
tag with `upload` on (`gh workflow run release.yml --ref v0.2.0 -f upload=true`).

`ci.yml` runs `cargo fmt --check`, `cargo clippy -D warnings` and
`cargo test --release` on both runner types for each pull request and push to
`main`.

Then smoke test the unpacked binaries as described below before announcing
the release.

## PyPI wheels

After the GitHub release is published, wrap its verified assets into wheels
and upload them. Nothing is recompiled, so PyPI carries the release bytes.

```sh
gh release download vX.Y.Z -R gpt-cmdr/TauDEM-fast -D assets
python -I scripts/release/build-wheels.py assets wheels
python -m twine check --strict wheels/*
python -m twine upload wheels/*
```

The script checks `SHA256SUMS`, reads the version from `rust/Cargo.toml`, and
writes a `win_amd64` wheel and a Linux wheel tagged
`manylinux_2_17_x86_64.manylinux2014_x86_64.musllinux_1_1_x86_64` (the musl
executable is static). There is no sdist. Install each wheel in a clean
environment and run `python -m taudem_fast --version` before announcing.

## Fallback: manual build

Use this path if the CLB runners are unavailable. During v0.1.0 preparation
the repository had no self-hosted runners, so v0.1.0 was built this way. Build
the release on the Windows workstation and on CLB Slurm. Both scripts build and
test the same clean, committed source using Rust 1.99.1 and `Cargo.lock`.
Record the commit and toolchain with the build evidence. Each binary archive
also contains `SOURCE.txt` with its revision.

### Windows x64

Use PowerShell 7.4 or later with rustup, Git, and the Visual Studio C++
Build Tools and Windows SDK available. The script uses the MSVC target and
statically links the C runtime.

```powershell
rustup toolchain install 1.99.1 --profile minimal
rustup target add --toolchain 1.99.1 x86_64-pc-windows-msvc
./scripts/release/build-release.ps1 -OutputDir ./dist
```

### Linux x64 on Slurm

Use a clean checkout of the same revision on job scratch. The build environment
needs rustup, Git, a host C toolchain, GNU tar and gzip, and binutils `readelf`.
Install the target inside the chosen environment.

```sh
rustup toolchain install 1.99.1 --profile minimal
rustup target add --toolchain 1.99.1 x86_64-unknown-linux-musl
```

From the cluster login node, request a job on a partition and account you can
use. Run the build from an x64 build environment inside the allocation. The
CLB CI build image can supply the host compiler and binutils through
`apptainer exec` (verify the image digest against the site inventory). Make
the checkout, rustup and Cargo directories, and output directory available in
the container. Copy completed archives to storage that survives job cleanup.

```sh
srun --partition="$PARTITION" --account="$ACCOUNT" --nodes=1 \
  --cpus-per-task=4 --mem=12G --time=01:00:00 --pty bash
export CARGO_BUILD_JOBS="$SLURM_CPUS_PER_TASK"
bash scripts/release/build-release.sh "$OUTPUT_DIR"
```

The Linux script uses Rust's musl target and `rust-lld` and rejects an ELF
interpreter or shared-library dependencies. The resulting executable does
not depend on the Slurm host's glibc version.

## Smoke test the unpacked binaries

Use `Input/Base/logan.tif` from
[TauDEM-Test-Data](https://github.com/dtarb/TauDEM-Test-Data) and the current
`origin/main` build on each of the two release targets. Build the baseline
and the candidate with the same compiler and target. Record the two revisions
and the input's SHA-256. Unpack the candidate archive and use its binary.

For each pair, run the following twice with fresh output directories and
`RAYON_NUM_THREADS=6`, pointing `exe` at the baseline and then the candidate.
On Windows use PowerShell's call operator (`& $exe`).

```sh
"$exe" delineate -z "$dem" --out "$output" --flow-direction-method d8 \
  --stream-area-sqmi 0.05 --emulate-ranks 8 --mode tiled --max-memory 2G
```

Compare the filenames and SHA-256 hashes of all eight files in each output
directory. The expected files are `filled_dem.tif`, `flow_direction.tif`,
`flow_accumulation_sqmi.tif`, `edge_contamination.tif`,
`subcatchments.geoparquet`, `streams.geoparquet`, `outlets.geoparquet`, and
`qa.json`. Keep optional receipt and profile JSON outside the comparison
directories because they record run-specific provenance and timings.

## Assemble release assets manually

The release workflow does this step itself. On the manual path, copy the Windows archive, Linux archive, and corresponding-source archive
into one directory. Use the Windows script to assemble the checksum file.

```powershell
./scripts/release/build-release.ps1 -OutputDir ./dist -ChecksumsOnly
```

On Linux you can create the same file and verify it from the asset directory.

```sh
sha256sum taudem-fast-v0.1.0-x86_64-pc-windows-msvc.zip \
  taudem-fast-v0.1.0-x86_64-unknown-linux-musl.tar.gz \
  taudem-fast-v0.1.0-source.tar.gz > SHA256SUMS
sha256sum -c SHA256SUMS
```

The source archive includes the exact Git tree, `Cargo.lock`, the vendored
Cargo sources and notices, and the source replacement config. Publish it
alongside both executable archives so recipients can obtain the corresponding
source. From the extracted source directory, run
`cargo +1.99.1 build --manifest-path rust/Cargo.toml --release --frozen`
with the appropriate Rust target and linker available. Set `TAUDEM_FAST_GIT_SHA`
to the revision in the source bundle's `SOURCE.txt` for receipt provenance.

Before tagging, confirm the COG-writer changes are on main and the Terrio pin
is the verified fork-main merge commit for the COG-writer changes. Rebuild
and rerun the tests and artifact smoke tests against the exact revision to be
tagged. Use [the v0.1.0 notes](release-notes/v0.1.0.md) and attach the archives
and `SHA256SUMS` when publication is approved.

## Dependency review

Checked on 2026-12-02 against the registry listings and official release notes.
The Rust manifest declares a minimum of 1.94. The packaging recipe uses 1.99.1.

| Direct dependency | Locked | Latest checked | Release findings |
|---|---|---|---|
| `lz4_flex` | 0.14.2 | 0.14.2 | The 2026-11-14 release fixes the nightly documentation build and includes 0.14.1's unsafe decoder fix. TauDEM-fast enables `safe-decode`. [Changelog](https://github.com/PSeitz/lz4_flex/blob/main/CHANGELOG.md#0142-2026-11-14) |
| `rayon` | 1.12.0 | 1.12.0 | The April 2026 release fixes a parallel character range boundary and adds const-sized slice windows. [Release history](https://github.com/rayon-rs/rayon/blob/main/RELEASES.md) |
| `serde_json` | 1.0.154 | 1.0.154 | The 2026-10-11 release supports `preserve_order` in `no_std` builds. [Release notes](https://github.com/serde-rs/json/releases/tag/v1.0.154) |
| `windows-sys` | 0.61.2 | 0.61.2 within the declared range. 0.101.0 is newer. | The 2026-11-30 release regenerates raw bindings and updates linking. Retain the pinned Windows APIs for the release. [Version history](https://docs.rs/crate/windows-sys/0.61.2) · [Version 101 notes](https://github.com/microsoft/windows-rs/releases/tag/101) |
| `terrio` | 0.10.0, CLB fork revision in `Cargo.lock` | 0.11.0 upstream | The 2026-12-01 upstream release improves LZW decoding and hardens readers. CLB fork PR #52 supplies the COG-writer changes used in the benchmark. Use the fork-main merge pin for this release. Evaluate any later upstream move with the full parity suite. [Upstream release](https://github.com/opengeos/terrio/releases/tag/v0.11.0) · [Fork PR #52](https://github.com/CLB-Engineering-Corporation/terrio/pull/52) |

CI tooling, checked on 2026-12-02 against the official release pages. The
workflows pin actions by commit.

| Tool | Pinned | Latest checked | Findings |
|---|---|---|---|
| `actions/checkout` | v7.0.1 (`3d3c42e`) | v7.0.1 | v7 blocks fork checkouts for `pull_request_target` and `workflow_run`. v7.0.1 escapes values passed to `--unset`. [Release](https://github.com/actions/checkout/releases/tag/v7.0.1) |
| `actions/upload-artifact` | v7.0.2 (`cf430e0`) | v7.0.2 | v7 is ESM and adds unzipped single-file uploads. v7.0.2 retries HTTP 429 responses. [Release](https://github.com/actions/upload-artifact/releases/tag/v7.0.2) |
| `actions/download-artifact` | v8.0.2 (`9000827`) | v8.0.2 | v8 fails on hash mismatches by default. v8.0.2 retries HTTP 429 responses. [Release](https://github.com/actions/download-artifact/releases/tag/v8.0.2) |
| PowerShell (fallback download) | 7.7.0, SHA-256 checked | 7.7.0 | The CLB Windows template already ships 7.7.0. [Release](https://github.com/PowerShell/PowerShell/releases/tag/v7.7.0) |
| Rust | 1.99.1 | 1.100.1 | The release scripts pin 1.99.1. CI uses the same toolchain so lints and tests match the release build. Move both together. [Releases](https://github.com/rust-lang/rust/releases) |

Run `cargo tree --manifest-path rust/Cargo.toml --locked --target all --format
'{p} {l}'` to reproduce the license inventory. The manual review found
GPL-3.0-compatible terms for the shipped features, including MIT, Apache-2.0,
BSD, Zlib, IJG, and Unicode notices. The Terrio package license also lists
MPL-2.0 for its separable point-cloud eigensolver. That feature is disabled
in the release builds. Preserve the notices for the vendored source,
including Terrio's licenses. The upstream TauDEM license text and the Cargo
SPDX identifier agree on GPL version 3.
