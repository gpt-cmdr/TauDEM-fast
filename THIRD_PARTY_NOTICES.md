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
  accompanied by non-optional `terrio-crs` `0.3.1`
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
    (also byte-for-byte identical to `terrio-crs` `0.3.1`'s `LICENSE`)
  - [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)
    (carries the general EPSG Geodetic Parameter Dataset attribution and the
    full verbatim `Apache License, Version 2.0` text; `terrio-crs` `0.3.1`'s
    dedicated `NOTICE` additionally attributes its compile-time-embedded
    `data/datum_anchor_epochs.tsv` table to the EPSG Geodetic Parameter Dataset
    owned by IOGP, derived through PROJ `9.9.0`'s database under the EPSG
    Dataset Terms of Use, <https://epsg.org/terms-of-use.html> — not the EPSG
    Dataset itself and not endorsed by IOGP)

### Capabilities and Features Compiled by `TauDEM-fast`

In [`rust/Cargo.toml`](rust/Cargo.toml), `taudem-fast` compiles
`taudem-fast-terrio` with default features disabled and two explicit pure-Rust
Cargo features enabled:

```toml
terrio = { package = "taudem-fast-terrio", version = "0.10.1", default-features = false, features = ["geotiff", "parquet"] }
```

- **Always-enabled capabilities in the compiled `taudem-fast-terrio` build
  (unconditional dependencies and modules, not gated by `geotiff` or `parquet`):**
  - CRS parsing, EPSG/WKT lookup, and PROJJSON export via non-optional
    `terrio-crs` `0.3.1` (`MIT`, compiled with `wbprojection-fallback`).
  - Core GeoTIFF and Cloud Optimized GeoTIFF (COG) reading and streaming tile
    writing, pure-Rust compression codecs, and GDAL-compatible overview
    resampling.
  - GeoJSON and Shapefile vector I/O (`src/lib.rs`).
- **Enabled Cargo features (`geotiff`, `parquet`):**
  - `geotiff` (`geotiff = []` in `taudem-fast-terrio` `Cargo.toml`): explicit
    Cargo feature marker selecting the pure-Rust GeoTIFF/COG surface when
    `default-features = false` (activates no optional crate dependencies).
  - `parquet`: activates the optional Apache Arrow and Parquet dependencies
    (`parquet`, `arrow-array`, `arrow-schema`, `arrow-ipc`, `arrow-buffer`,
    `arrow-select`, and `bytes` under `Apache-2.0`, `Apache-2.0 AND MIT`, and
    `MIT`) for GeoParquet 1.1 vector I/O (including Hilbert spatial ordering).
- **Disabled optional features (not compiled into `taudem-fast`):**
  All other optional `taudem-fast-terrio` Cargo features are disabled in
  `taudem-fast` builds, including `pointcloud` (which gates `pub mod pointcloud`,
  containing the separable Eigen-derived self-adjoint eigensolver
  `src/pointcloud/filters/selfadjoint.rs` reflected by `MPL-2.0` in the
  crate-wide license expression), `avif`, `cad`, `drivers`, `filegdb`,
  `flatgeobuf`, `gdal`, `grib`, `hecras`, `jp2`, `jxl`, `lerc`, `libzstd`,
  `libzstd-ept`, `libzstd-geoparquet`, `libzstd-geotiff`, `lzma`, `ndarray`,
  `netcdf-hdf5`, `osm`, `parquet-zstd`, `remote`, `ring-fallback`, `sqlite`,
  `tiles`, `xlsx`, and `zarr`.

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
Zstandard, and Eigen).

---

## 3. Other Rust Dependencies (`rust/Cargo.toml` / `rust/Cargo.lock`)

Direct dependencies declared in [`rust/Cargo.toml`](rust/Cargo.toml) alongside
`taudem-fast-terrio`:

| Crate | Locked Version | Declared License | Bundled Notice / Role in `taudem-fast` |
|---|---|---|---|
| `lz4_flex` | `0.14.2` (`std`, `safe-decode`) | `MIT` | Pure-Rust LZ4 compression for tiled and band caches — verbatim license in [`licenses/lz4_flex-0.14.2/LICENSE`](licenses/lz4_flex-0.14.2/LICENSE) (also covers transitive `lz4_flex` `0.13.2` and `0.11.7` with byte-identical text) |
| `rayon` | `1.12.0` | `MIT OR Apache-2.0` | Data-parallel worker thread pool (`Apache-2.0` in [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)) |
| `serde_json` | `1.0.154` | `MIT OR Apache-2.0` | JSON serialization for QA, profiling, and run receipts (`Apache-2.0` in [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)) |
| `windows-sys` | `0.61.2` (`cfg(windows)`) | `MIT OR Apache-2.0` | Win32 system, process, and thread API bindings on Windows (`Apache-2.0` in [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)) |

### Bundled Verbatim Binary-Distribution License and Notice Files

All compiled crates in the locked `x86_64-pc-windows-msvc` and
`x86_64-unknown-linux-musl` dependency graphs are under GPL-3.0-compatible
licenses (reproduce the compiled runtime inventory with
`cargo +1.99.1 tree --manifest-path rust/Cargo.toml --locked --target <target> -e normal,no-proc-macro --format "{p} {l}"`).
Verbatim license and `NOTICE` files bundled in the repository, standalone
Windows/Linux binary archives, and PyPI wheel `.dist-info/licenses/` metadata:

- **`snap` `1.1.2` (`BSD-3-Clause`):** Copyright 2011, The Snappy-Rust Authors —
  Snappy codec used by `parquet`. Verbatim license bundled at
  [`licenses/snap-1.1.2/COPYING`](licenses/snap-1.1.2/COPYING).
- **`lz4_flex` `0.14.2` (`0.13.2`, `0.11.7`, `MIT`):** Copyright (c) 2020 Pascal
  Seitz — pure-Rust LZ4 codec. Verbatim license bundled at
  [`licenses/lz4_flex-0.14.2/LICENSE`](licenses/lz4_flex-0.14.2/LICENSE).
- **Apache Arrow & Parquet (`parquet`, `arrow-buffer`, `arrow-data`,
  `arrow-ipc`, `arrow-schema`, `arrow-select` `59.3.3` under `Apache-2.0`;
  `arrow-array` `59.3.3` under `Apache-2.0 AND MIT`):** Copyright 2016–2026 The
  Apache Software Foundation, plus `chronoutil` MIT notice (Copyright (c)
  2020–2022 Oliver Margetts) in `arrow-array`. Verbatim `NOTICE.txt` bundled at
  [`licenses/arrow-59.3.3/NOTICE.txt`](licenses/arrow-59.3.3/NOTICE.txt),
  verbatim `arrow-array` MIT license bundled at
  [`licenses/arrow-array-59.3.3/LICENSE-MIT`](licenses/arrow-array-59.3.3/LICENSE-MIT),
  and full `Apache-2.0` license text reproduced in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE).
- **Brotli & Dropbox no-stdlib allocators (`brotli` `8.0.4` under
  `BSD-3-Clause AND MIT`; `brotli-decompressor` `5.0.3` under `BSD-3-Clause/MIT`;
  `alloc-no-stdlib` `2.0.4` and `alloc-stdlib` `0.2.4` under `BSD-3-Clause`):**
  Copyright (c) 2016 Dropbox, Inc., and Copyright (c) 2009, 2010, 2013–2016 by
  the Brotli Authors (`alloc-no-stdlib` `2.0.4` and `brotli-decompressor`
  `5.0.3` carry byte-identical `BSD-3-Clause` files, and `alloc-stdlib` `0.2.4`
  comes from the same `dropbox/rust-alloc-no-stdlib` repository). Verbatim
  license files bundled at
  [`licenses/brotli-8.0.4/LICENSE.BSD-3-Clause`](licenses/brotli-8.0.4/LICENSE.BSD-3-Clause)
  and [`licenses/brotli-8.0.4/LICENSE.MIT`](licenses/brotli-8.0.4/LICENSE.MIT).
- **`encoding_rs` `0.8.44` (`(Apache-2.0 OR MIT) AND BSD-3-Clause`):** Copyright
  Mozilla Foundation and Copyright © WHATWG (Apple, Google, Mozilla, Microsoft).
  Verbatim copyright and WHATWG `BSD-3-Clause` notices bundled at
  [`licenses/encoding_rs-0.8.44/COPYRIGHT`](licenses/encoding_rs-0.8.44/COPYRIGHT)
  and
  [`licenses/encoding_rs-0.8.44/LICENSE-WHATWG`](licenses/encoding_rs-0.8.44/LICENSE-WHATWG).
- **`jpeg-encoder` `0.6.1` / `0.7.1` (`(MIT OR Apache-2.0) AND IJG`;
  `jpeg-decoder` `0.3.2`, `MIT OR Apache-2.0`):** This software is based in part
  on the work of the Independent JPEG Group (Copyright (C) 1991–2020, Thomas G.
  Lane, Guido Vollbeding). Verbatim IJG terms bundled at
  [`licenses/jpeg-encoder-0.7.1/LICENSE-IJG`](licenses/jpeg-encoder-0.7.1/LICENSE-IJG)
  (also noted in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)).

### Dual-Licensed `Apache-2.0`, `Zlib`, and Host `proc-macro` Dependencies

- **Single- and dual-licensed `Apache-2.0` runtime crates:** Compiled crates
  offering `Apache-2.0` (`approx`, `flatbuffers`, `zopfli`, `flate2`,
  `fdeflate`, `geo`, `geo-types`, `rstar`, `spade`, `rayon`, `rayon-core`,
  `serde`, `serde_core`, `serde_json`, `bytemuck`, `image-webp`, `png`, `weezl`,
  `wbgeotiff`, `wbhdf`, `wbprojection`, `wbraster`, `wbvector`, `zune-core`,
  `zune-jpeg`, `zune-jpegxl`, `zerocopy`, `rustix`, `linux-raw-sys`,
  `windows-sys`, `windows-link`, `chrono`, `crc32fast`, `crossbeam-*`,
  `hashbrown`, `indexmap`, `jxl-*`, `miniz_oxide`, `num-*`, `rand*`, `tar`,
  `tempfile`, `thiserror`, `typed-path`, and other `MIT OR Apache-2.0` /
  `Apache-2.0 OR MIT` runtime dependencies) are distributed under `Apache-2.0`.
  The full `Apache License, Version 2.0` text is bundled verbatim in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE);
  outside `arrow-*` and `parquet` (`licenses/arrow-59.3.3/NOTICE.txt`), none of
  those crates carry an Apache `NOTICE` file.
- **`Zlib` / `Unlicense` / `0BSD` / `CC0-1.0` / `MIT-0` crates:** `zlib-rs`
  (`0.6.9`) and `foldhash` (`0.2.0`) under `Zlib`, together with `adler2`
  (`0BSD OR MIT OR Apache-2.0`), `constant_time_eq`
  (`CC0-1.0 OR MIT-0 OR Apache-2.0`), and `byteorder`, `byteorder-lite`,
  `memchr`, `same-file`, and `winapi-util` (`Unlicense OR MIT`), impose no
  binary-distribution notice requirement.
- **Excluded / build-host-only crates:** Native C Zstandard (`zstd` /
  `zstd-sys`) and `clap` are not present in `rust/Cargo.lock` or compiled into
  `taudem-fast` (pure-Rust `ruzstd` `0.8.3` under `MIT` provides Zstandard
  decoding, and Meta Platforms' Zstandard BSD notice is also retained in
  [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE)).
  `unicode-ident` `1.0.27` (`(MIT OR Apache-2.0) AND Unicode-3.0`) is a
  compile-time `proc-macro` dependency (`syn` / `proc-macro2`) and is not linked
  into the distributed `taudem-fast` binary.

Corresponding-source release archives (`taudem-fast-v<version>-source.tar.gz`)
built by [`scripts/release/build-release.sh`](scripts/release/build-release.sh)
vendor the complete locked Cargo dependency sources and crate license files via
`cargo vendor`.

---

## Appendix A. Compiled Single-License `MIT` Dependency Notices

In addition to the standalone verbatim `MIT` license files bundled at
[`licenses/taudem-fast-terrio/LICENSE`](licenses/taudem-fast-terrio/LICENSE),
[`licenses/lz4_flex-0.14.2/LICENSE`](licenses/lz4_flex-0.14.2/LICENSE),
[`licenses/arrow-array-59.3.3/LICENSE-MIT`](licenses/arrow-array-59.3.3/LICENSE-MIT),
and [`licenses/brotli-8.0.4/LICENSE.MIT`](licenses/brotli-8.0.4/LICENSE.MIT),
the following single-license `MIT` Rust crates are compiled in the locked
`taudem-fast` runtime dependency graph (`x86_64-pc-windows-msvc` and
`x86_64-unknown-linux-musl`) under the standard MIT permission notice and
warranty disclaimer reproduced below:

- `bin-rs` `0.0.10`, `0.1.0` (<https://github.com/mith-mmk/bin-rs>):
  `Copyright (c) 2023 MITH@mmk`
- `bytes` `1.12.2` (<https://github.com/tokio-rs/bytes>):
  `Copyright (c) 2018 Carl Lerche`
- `fax` `0.2.7` (<https://github.com/pdf-rs/fax>):
  `Copyright © 2021 The pdf-rs contributers.`
- `float_next_after` `2.0.0` (<https://gitlab.com/bronsonbdevost/next_afterf>):
  `Copyright (c) 2020 Scripta Qumranica Electronica` (Created by Bronson Brown-deVost)
- `geographiclib-rs` `0.2.7` (<https://github.com/georust/geographiclib-rs>):
  `Copyright (c) 2019` (`georust/geographiclib-rs` contributors)
- `i_float` `1.16.0`, `i_key_sort` `0.10.3`, `i_shape` `1.18.0`, `i_tree` `0.18.0`
  (<https://github.com/iShape-Rust>):
  `Copyright (c) 2023 iShape-Rust`, `Copyright (c) 2024 iShape-Rust` (Nail Sharipov)
- `libm` `0.2.16` (<https://github.com/rust-lang/compiler-builtins>):
  `Copyright (c) 2018 Jorge Aparicio` and `rust-lang/libm` contributors (see
  the verbatim `libm` third-party attribution and `exp2` BSD-2-Clause notice
  reproduced below; Sun Microsystems `fdlibm` `atan`/`atan2` notices also
  appear in [`licenses/taudem-fast-terrio/NOTICE`](licenses/taudem-fast-terrio/NOTICE))
- `lz4_flex` `0.11.7`, `0.13.2`, `0.14.2` (<https://github.com/pseitz/lz4_flex>):
  `Copyright (c) 2020 Pascal Seitz` (verbatim file:
  [`licenses/lz4_flex-0.14.2/LICENSE`](licenses/lz4_flex-0.14.2/LICENSE))
- `ordered-float` `5.5.1` (<https://github.com/reem/rust-ordered-float>):
  `Copyright (c) 2015 Jonathan Reem`
- `quick-xml` `0.42.0` (<https://github.com/tafia/quick-xml>):
  `Copyright (c) 2016 Johann Tuffe`
- `ruzstd` `0.8.3` (<https://github.com/KillingSpark/zstd-rs>):
  `Copyright (c) 2019 Moritz Borcherding`
- `simd-adler32` `0.3.10` (<https://github.com/mcountryman/simd-adler32>):
  `Copyright (c) [2021] [Marvin Countryman]`
- `taudem-fast-terrio` `0.10.1` and `terrio-crs` `0.3.1`
  (<https://github.com/opengeos/terrio>):
  `Copyright (c) 2026 Qiusheng Wu and Terrio contributors` (verbatim file:
  [`licenses/taudem-fast-terrio/LICENSE`](licenses/taudem-fast-terrio/LICENSE))
- `tiff` `0.11.3` (<https://github.com/image-rs/image-tiff>):
  `Copyright (c) 2018 PistonDevelopers` (The `image-rs` Developers)
- `tracing` `0.1.44` and `tracing-core` `0.1.36`
  (<https://github.com/tokio-rs/tracing>):
  `Copyright (c) 2019 Tokio Contributors` (with `tracing-core` `src/spin`:
  `Copyright (c) 2014 Mathijs van de Nes`)
- `twox-hash` `2.1.5` (<https://github.com/shepmaster/twox-hash>):
  `Copyright (c) 2015 Jake Goulding`
- `webp-rust` `0.2.1`, `0.5.0` (<https://github.com/mith-mmk/webp-rust>):
  `Copyright (c) 2026 MITH@mmk`
- `zip` `8.6.0`, `9.9.0` (<https://github.com/zip-rs/zip2>):
  `Copyright (c) 2014 Mathijs van de Nes`
- `zmij` `1.0.23` (<https://github.com/dtolnay/zmij>):
  David Tolnay and `zmij` contributors
- `zrip` `0.8.34`, `zrip-core` `0.14.7`, `zrip-decode` `0.8.25`,
  `zrip-encode` `0.10.11` (<https://github.com/paddor/zrip>):
  `Copyright (c) 2026 Patrik Wenger`

```text
MIT License

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### `libm` `0.2.16` Third-Party Attributions & `exp2` Notice

`i_float` `1.16.0` invokes `libm::exp2` on both compiled release targets. The
applicable third-party copyright attributions from locked `libm` `0.2.16`
(`LICENSE.txt`) and the complete BSD-2-Clause notice from `src/math/exp2.rs`
are reproduced verbatim below:

```text
This Rust library contains the following copyrights:

    Copyright (c) 2018 Jorge Aparicio

Portions of this software are derived from third-party works licensed under
terms compatible with the above MIT license:

* musl libc https://www.musl-libc.org/. This library contains the following
  copyright:

      Copyright © 2005-2020 Rich Felker, et al.

* The CORE-MATH project https://core-math.gitlabpages.inria.fr/. CORE-MATH
  routines are available under the MIT license on a per-file basis.

The musl libc COPYRIGHT file also includes the following notice relevant to
math portions of the library:

------------------------------------------------------------------------------
Much of the math library code (src/math/* and src/complex/*) is
Copyright © 1993,2004 Sun Microsystems or
Copyright © 2003-2011 David Schultz or
Copyright © 2003-2009 Steven G. Kargl or
Copyright © 2003-2009 Bruce D. Evans or
Copyright © 2008 Stephen L. Moshier or
Copyright © 2017-2018 Arm Limited
and labelled as such in comments in the individual source files. All
have been licensed under extremely permissive terms.
------------------------------------------------------------------------------
```

```text
origin: FreeBSD /usr/src/lib/msun/src/s_exp2.c

Copyright (c) 2005 David Schultz <das@FreeBSD.ORG>
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR AND CONTRIBUTORS ``AS IS'' AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED.  IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```
