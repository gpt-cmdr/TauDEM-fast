# Third-Party Notices and Attribution

`TauDEM-fast` (`taudem-fast`) is distributed under the **GNU General Public
License, Version 3 (`GPL-3.0-only`)**. See [`LICENSE`](LICENSE),
[`GPLv3license.txt`](GPLv3license.txt), and the upstream TauDEM notice in
[`license.txt`](license.txt).

This document summarizes upstream authorship and third-party open-source
software notices for the `taudem-fast` source repository, standalone release
archives, and PyPI binary wheels.

---

## 1. Upstream TauDEM (`GPL-3.0-only`)

- **Project:** TauDEM (Terrain Analysis Using Digital Elevation Models) —
  <https://github.com/dtarb/TauDEM> (<http://hydrology.usu.edu/taudem>)
- **Author & Copyright:** Copyright (C) 2014 **David Tarboton, Utah State University**
- **License:** `GPL-3.0-only` (GNU General Public License, Version 3, 29 June
  2007)
- **Bundled Notice & License Texts:**
  - [`license.txt`](license.txt) (also included in binary release archives and
    PyPI wheels as `UPSTREAM-LICENSE.txt` and `license.txt`)
  - [`LICENSE`](LICENSE) / [`GPLv3license.txt`](GPLv3license.txt)

`TauDEM-fast` is a single-process multithreaded Rust port of TauDEM's
hydrologic terrain-analysis algorithms and workflows (`pitremove`,
`d8flowdir`, `aread8`, `threshold`, `streamnet`, `dinfflowdir`, `areadinf`,
and `dinfdistdown`, together with fused `pipeline`, `delineate`, `polygonize`,
and `edge-qa` commands), preserving upstream C++ TauDEM sources in [`src/`](src/)
as the reference specification. Depression-filling and tiled out-of-core
streaming algorithms also follow published literature by Barnes, Lehman &
Mulla (2014), Barnes (2016), and Barnes (2017) as documented in
[`rust/README.md`](rust/README.md).

---

## 2. `taudem-fast-terrio` (`0.10.1`) and `terrio-crs` (`0.3.1`)

- **Crate:** `taudem-fast-terrio` `0.10.1` (Rust library name `terrio`),
  accompanied by `terrio-crs` `0.3.1`
- **Upstream Project:** [`opengeos/terrio`](https://github.com/opengeos/terrio)
- **Packaged Fork:** [`CLB-Engineering-Corporation/terrio`](https://github.com/CLB-Engineering-Corporation/terrio)
  at commit `a2bc99859cba4d97d5412a7c4485eabfda5ab3a4` (see
  [`scripts/release/prepare-terrio-crate.py`](scripts/release/prepare-terrio-crate.py))
- **Authors & Copyright:** Copyright (c) 2026 **Qiusheng Wu and Terrio contributors**
- **Declared Crate License Expression:**
  - `taudem-fast-terrio`: `MIT AND MPL-2.0 AND Apache-2.0`
  - `terrio-crs`: `MIT`
- **Verbatim License & Notice Files:**
  - [`licenses/taudem-fast-terrio/LICENSE`](licenses/taudem-fast-terrio/LICENSE)
  - [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)

### Features Compiled by `TauDEM-fast`

In [`rust/Cargo.toml`](rust/Cargo.toml), `taudem-fast` compiles
`taudem-fast-terrio` with default features disabled and only two pure-Rust
feature subsets enabled:

```toml
terrio = { package = "taudem-fast-terrio", version = "0.10.1", default-features = false, features = ["geotiff", "parquet"] }
```

- **Enabled features (`geotiff`, `parquet`):**
  - `geotiff`: GeoTIFF and Cloud Optimized GeoTIFF (COG) reading and streaming
    tile writing, pure-Rust compression codecs, GDAL-compatible overview
    resampling, and Shapefile / GeoJSON vector I/O.
  - `parquet`: Apache Arrow and GeoParquet 1.1 vector output (`arrow-*` /
    `parquet` crates under `Apache-2.0` / `Apache-2.0 AND MIT`, Hilbert spatial
    ordering), plus CRS parsing and PROJJSON export via `terrio-crs` `0.3.1`
    (`MIT`, `wbprojection-fallback`).
- **Disabled optional features (not compiled into `taudem-fast`):**
  All other optional `taudem-fast-terrio` Cargo features are disabled in
  `taudem-fast` builds, including `pointcloud` (which contains the separable
  Eigen-derived self-adjoint eigensolver
  `src/pointcloud/filters/selfadjoint.rs` reflected by `MPL-2.0` in the
  crate-wide license expression), `avif`, `cad`, `drivers`, `filegdb`,
  `flatgeobuf`, `gdal`, `grib`, `hecras`, `jp2`, `jxl`, `lerc`, `libzstd`,
  `lzma`, `ndarray`, `netcdf-hdf5`, `osm`, `parquet-zstd`, `remote`,
  `ring-fallback`, `sqlite`, `tiles`, `xlsx`, and `zarr`.

### Adapted Source Notice in `rust/src/aoi.rs`

- [`rust/src/aoi.rs`](rust/src/aoi.rs) (`SPDX-License-Identifier: GPL-3.0-only AND MIT`):
  The polygon scanline filler and `all_touched` line walker for area-of-interest
  masks are adapted from Terrio's `ops/rasterize.rs` (`MIT`, Copyright (c) 2026
  Qiusheng Wu and Terrio contributors), itself translated from GDAL 3.13.3
  `alg/llrasterize.cpp` and `alg/gdalrasterize.cpp` (`MIT`, Copyright (c) 2000
  Frank Warmerdam; Copyright (c) 2008–2015 Even Rouault).

### Upstream Projects Credited in `licenses/taudem-fast-terrio/NOTICE`

`taudem-fast-terrio` ports and adapts code and geodetic metadata from several
open-source projects and retains their full copyright notices and license texts
verbatim in [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)
(including GDAL, PROJ, JTS Topology Suite, EPSG Geodetic Parameter Dataset,
Esri projection engine data, Apache Arrow, DuckDB spatial, Independent JPEG
Group, libtiff, libdeflate, Whitebox `wbraster`, `webp-rust`, PDAL, nanoflann,
and Eigen).

---

## 3. Other Rust Dependencies (`rust/Cargo.toml` / `rust/Cargo.lock`)

Direct dependencies declared in [`rust/Cargo.toml`](rust/Cargo.toml) alongside
`taudem-fast-terrio`:

| Crate | Version Spec | Declared License | Role in `taudem-fast` |
|---|---|---|---|
| `lz4_flex` | `0.14.2` (`std`, `safe-decode`) | `MIT` | Pure-Rust LZ4 compression for tiled and band caches |
| `rayon` | `1.12` | `MIT OR Apache-2.0` | Data-parallel worker thread pool |
| `serde_json` | `1` | `MIT OR Apache-2.0` | JSON serialization for QA, profiling, and run receipts |
| `windows-sys` | `0.61.2` (`cfg(windows)`) | `MIT OR Apache-2.0` | Win32 system, process, and thread API bindings on Windows |

Notable transitive Rust dependencies compiled in the locked `geotiff` +
`parquet` dependency graph (all under GPL-3.0-compatible licenses; reproduce
the full inventory with
`cargo tree --manifest-path rust/Cargo.toml --locked --target all --format "{p} {l}"`):

- **Apache Arrow & Parquet (`arrow-*`, `parquet` `59.x`, `Apache-2.0` /
  `Apache-2.0 AND MIT`):** Copyright 2016–2026 The Apache Software Foundation
  (notice reproduced in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)).
- **JPEG codec (`jpeg-encoder`, `(MIT OR Apache-2.0) AND IJG`; `jpeg-decoder`,
  `MIT OR Apache-2.0`):** This software is based in part on the work of the
  Independent JPEG Group (also noted in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)).
- **Compression, raster, geometry, and text crates:** `tiff`, `zrip`,
  `webp-rust`, `quick-xml`, `geographiclib-rs` (`MIT`); `geo`, `rstar`,
  `spade`, `flate2`, `fdeflate`, `image-webp`, `png`, `weezl`, `wbprojection`,
  `wbraster`, `wbvector` (`MIT OR Apache-2.0`); `zlib-rs`, `foldhash` (`Zlib`);
  `zune-core`, `zune-jpeg`, `zune-jpegxl` (`MIT OR Apache-2.0 OR Zlib`);
  `snap`, `alloc-no-stdlib`, `alloc-stdlib` (`BSD-3-Clause`); `brotli`
  (`BSD-3-Clause AND MIT`); `encoding_rs` (`(Apache-2.0 OR MIT) AND BSD-3-Clause`);
  `unicode-ident` (`(MIT OR Apache-2.0) AND Unicode-3.0`).

Corresponding-source release archives (`taudem-fast-v<version>-source.tar.gz`)
built by [`scripts/release/build-release.sh`](scripts/release/build-release.sh)
vendor the complete locked Cargo dependency sources and crate license files via
`cargo vendor`.
