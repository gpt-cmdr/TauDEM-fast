#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Stage a standalone crates.io package for ``taudem-fast-terrio``.

Packages ``crates/terrio`` from a checkout of ``CLB-Engineering-Corporation/terrio``
at the pinned commit ``a2bc99859cba4d97d5412a7c4485eabfda5ab3a4`` as the standalone
crate ``taudem-fast-terrio`` version ``0.10.1`` (library name ``terrio``):

- Preserves upstream license ``MIT AND MPL-2.0 AND Apache-2.0``, ``LICENSE``,
  and ``NOTICE`` verbatim.
- Generates an attribution ``README.md`` pointing to ``opengeos/terrio`` and
  the CLB fork commit.
- Flattens ``workspace = true`` dependency specs from the fork root ``Cargo.toml``.
- Replaces the path dependency on ``terrio-crs`` with published ``terrio-crs = "0.3.1"``.
- Strips the optional ``zstd-rust`` git dependency and feature (which ``cargo publish``
  rejects even when optional; ``taudem-fast`` uses ``zrip`` with
  ``default-features = false, features = ["geotiff", "parquet"]``).
- Excludes CLI/Python/JS/test/bench crates and integration test fixtures so the
  ``.crate`` archive stays compact and self-contained.

Usage:
    python3 scripts/release/prepare-terrio-crate.py \
        --terrio-dir /path/to/terrio-checkout \
        --out-dir /path/to/staged-taudem-fast-terrio
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any

EXPECTED_REV = "a2bc99859cba4d97d5412a7c4485eabfda5ab3a4"
CRATE_NAME = "taudem-fast-terrio"
CRATE_VERSION = "0.10.1"
TERRIO_CRS_VERSION = "0.3.1"

def render_readme(rev: str) -> str:
    short_rev = rev[:8]
    return f"""# {CRATE_NAME}

Pure-Rust geospatial raster, vector, and point-cloud data I/O library.

This crate is a fork of [opengeos/terrio](https://github.com/opengeos/terrio)
packaged from [CLB-Engineering-Corporation/terrio](https://github.com/CLB-Engineering-Corporation/terrio)
at commit `{rev}` (`{short_rev}`) so that
[`taudem-fast`](https://crates.io/crates/taudem-fast) can be published to
crates.io without git dependencies.

## What this fork includes beyond upstream `terrio 0.10.0`

- TauDEM integration APIs (`CompressedTile`, `TileEncoder`, `TileGrid`, root
  `RasterElement`, streaming tile writer helpers).
- Streaming Cloud Optimized GeoTIFF (COG) tile compression, Float32 GDAL cubic
  overviews, zero-copy slab sharing, and buffered spool copies (CLB PRs #49,
  #51, #52).

## Packaging adjustments for crates.io

1. Depends on published `terrio-crs = "{TERRIO_CRS_VERSION}"` from crates.io.
2. Removes the fork's optional `zstd-rust` git dependency (pure-Rust Zstandard
   uses crates.io `zrip`, matching `taudem-fast`'s `default-features = false,
   features = ["geotiff", "parquet"]` build).
3. Keeps the Rust library name `terrio` so downstream crates can depend on it as:

```toml
terrio = {{ package = "{CRATE_NAME}", version = "{CRATE_VERSION}", default-features = false, features = ["geotiff", "parquet"] }}
```

## License and Attribution

Copyright (c) 2026 Qiusheng Wu and Terrio contributors.

Licensed under `MIT AND MPL-2.0 AND Apache-2.0`, matching upstream
[opengeos/terrio](https://github.com/opengeos/terrio). See `LICENSE` and
`NOTICE` (included verbatim in this crate) for upstream copyright notices and
third-party attributions (including GDAL, PROJ, JTS, PDAL, nanoflann, and Eigen).
"""


def toml_escape(s: str) -> str:
    return (
        s.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )


def format_value(val: Any) -> str:
    if isinstance(val, bool):
        return "true" if val else "false"
    if isinstance(val, int):
        return str(val)
    if isinstance(val, float):
        return repr(val)
    if isinstance(val, str):
        return f'"{toml_escape(val)}"'
    if isinstance(val, list):
        inner = ", ".join(format_value(v) for v in val)
        return f"[{inner}]"
    if isinstance(val, dict):
        items = ", ".join(f"{format_key(k)} = {format_value(v)}" for k, v in val.items())
        return "{ " + items + " }"
    raise TypeError(f"Unsupported TOML value: {val!r}")


def format_key(key: str) -> str:
    if key and all(c.isalnum() or c in "-_" for c in key):
        return key
    return f'"{toml_escape(key)}"'


def resolve_dep(name: str, spec: Any, ws_deps: dict[str, Any]) -> dict[str, Any]:
    """Resolve a possibly workspace-inherited dependency spec into a plain table."""
    if isinstance(spec, str):
        return {"version": spec}
    if not isinstance(spec, dict):
        raise ValueError(f"Unexpected dependency spec for {name}: {spec!r}")

    merged: dict[str, Any] = {}
    if spec.get("workspace"):
        if name not in ws_deps:
            raise KeyError(f"Workspace dependency {name!r} not found in root Cargo.toml")
        ws_val = ws_deps[name]
        if isinstance(ws_val, str):
            merged["version"] = ws_val
        elif isinstance(ws_val, dict):
            merged.update(ws_val)
        else:
            raise ValueError(f"Unexpected workspace spec for {name}: {ws_val!r}")

        # Merge features (workspace + member) cleanly without duplicates.
        ws_feats = list(merged.get("features", []))
        mem_feats = list(spec.get("features", []))
        combined_feats: list[str] = []
        for f in ws_feats + mem_feats:
            if f not in combined_feats:
                combined_feats.append(f)

        for k, v in spec.items():
            if k in ("workspace", "features"):
                continue
            merged[k] = v
        if combined_feats:
            merged["features"] = combined_feats
    else:
        merged.update(spec)

    if name == "terrio-crs":
        merged.pop("path", None)
        merged["version"] = TERRIO_CRS_VERSION

    if "git" in merged or "path" in merged:
        raise ValueError(f"Disallowed git/path dependency remained for {name!r}: {merged!r}")

    return merged


def write_dep_table(lines: list[str], header: str, deps: dict[str, Any], ws_deps: dict[str, Any]) -> None:
    resolved: dict[str, dict[str, Any]] = {}
    for name, spec in deps.items():
        if name == "zstd-rust":
            continue
        resolved[name] = resolve_dep(name, spec, ws_deps)
    if not resolved:
        return
    lines.append(f"[{header}]")
    for name, spec in resolved.items():
        if list(spec.keys()) == ["version"]:
            lines.append(f"{format_key(name)} = {format_value(spec['version'])}")
        else:
            # Put version first for readability.
            ordered: dict[str, Any] = {}
            if "version" in spec:
                ordered["version"] = spec["version"]
            for k, v in spec.items():
                if k != "version":
                    ordered[k] = v
            lines.append(f"{format_key(name)} = {format_value(ordered)}")
    lines.append("")


def build_cargo_toml(root_toml: dict[str, Any], crate_toml: dict[str, Any], rev: str) -> str:
    ws_pkg = root_toml["workspace"]["package"]
    ws_deps = root_toml["workspace"]["dependencies"]
    pkg = crate_toml["package"]

    edition = ws_pkg["edition"] if isinstance(pkg.get("edition"), dict) else pkg["edition"]
    rust_version = ws_pkg["rust-version"] if isinstance(pkg.get("rust-version"), dict) else pkg["rust-version"]
    license_expr = pkg["license"]
    if license_expr != "MIT AND MPL-2.0 AND Apache-2.0":
        raise ValueError(f"Unexpected upstream terrio license: {license_expr!r}")

    short_rev = rev[:8]
    lines: list[str] = [
        "[package]",
        f"name = {format_value(CRATE_NAME)}",
        f"version = {format_value(CRATE_VERSION)}",
        f"edition = {format_value(edition)}",
        f"rust-version = {format_value(rust_version)}",
        f"license = {format_value(license_expr)}",
        f'authors = ["Qiusheng Wu <giswqs@gmail.com>", "William M. Katzenmeyer"]',
        f"description = {format_value(f'Pure-Rust geospatial raster, vector and point cloud data I/O (fork of opengeos/terrio at {short_rev} for taudem-fast)')}",
        'repository = "https://github.com/CLB-Engineering-Corporation/terrio"',
        'homepage = "https://github.com/opengeos/terrio"',
        f'documentation = "https://docs.rs/{CRATE_NAME}"',
        'readme = "README.md"',
        'keywords = ["gis", "geospatial", "raster", "vector", "geotiff"]',
        'categories = ["science::geo", "parser-implementations", "encoding"]',
        "autobins = false",
        "autoexamples = false",
        "autotests = false",
        "autobenches = false",
        "",
        "[lib]",
        'name = "terrio"',
        'path = "src/lib.rs"',
        "",
    ]

    docs_meta = pkg.get("metadata", {}).get("docs", {}).get("rs")
    if isinstance(docs_meta, dict) and docs_meta:
        lines.append("[package.metadata.docs.rs]")
        # Build docs.rs with the default pure-Rust geotiff + parquet feature set
        # rather than all-features (which would pull optional C/divergent drivers).
        lines.append('features = ["geotiff", "parquet"]')
        if "rustdoc-args" in docs_meta:
            lines.append(f"rustdoc-args = {format_value(docs_meta['rustdoc-args'])}")
        lines.append("")

    # [dependencies]
    write_dep_table(lines, "dependencies", crate_toml.get("dependencies", {}), ws_deps)

    # [features]
    # Default to the minimal geotiff + parquet feature set used by taudem-fast
    # so `cargo publish` verification builds the exact pure-Rust subset without
    # pulling optional third-party driver features (hecras, flatgeobuf, remote, etc.).
    features = crate_toml.get("features", {})
    lines.append("[features]")
    for feat_name, feat_deps in features.items():
        if feat_name == "zstd-rust":
            continue
        if feat_name == "default":
            cleaned = ["geotiff", "parquet"]
        else:
            cleaned = [f for f in feat_deps if f not in ("zstd-rust", "dep:zstd-rust")]
        lines.append(f"{format_key(feat_name)} = {format_value(cleaned)}")
    lines.append("")

    # [target.<cfg>.dependencies]
    for cfg_expr, cfg_table in crate_toml.get("target", {}).items():
        deps = cfg_table.get("dependencies", {})
        if deps:
            write_dep_table(lines, f"target.{format_key(cfg_expr)}.dependencies", deps, ws_deps)

    # Silence unexpected_cfgs warnings for the stripped optional zstd-rust feature.
    lines.extend(
        [
            "[lints.rust.unexpected_cfgs]",
            'level = "allow"',
            'check-cfg = [\'cfg(feature, values("zstd-rust"))\']',
            "",
        ]
    )

    return "\n".join(lines).rstrip() + "\n"


def verify_git_rev(terrio_dir: Path, expected: str) -> str:
    rev = subprocess.check_output(
        ["git", "-C", str(terrio_dir), "rev-parse", "--verify", "HEAD"],
        text=True,
    ).strip()
    if expected and rev != expected:
        raise SystemExit(
            f"terrio checkout HEAD is {rev}, expected {expected}. "
            "Pass --allow-any-rev only when intentionally bumping the pinned revision."
        )
    return rev


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--terrio-dir", type=Path, required=True, help="Checkout of CLB-Engineering-Corporation/terrio")
    parser.add_argument("--out-dir", type=Path, required=True, help="Output directory for staged taudem-fast-terrio crate")
    parser.add_argument("--allow-any-rev", action="store_true", help="Skip exact commit SHA verification")
    args = parser.parse_args()

    terrio_dir = args.terrio_dir.resolve()
    out_dir = args.out_dir.resolve()

    if out_dir == terrio_dir or terrio_dir.is_relative_to(out_dir):
        raise SystemExit(
            f"Refusing to overwrite output directory {out_dir}: "
            f"it is equal to or contains the source checkout {terrio_dir}."
        )

    rev = verify_git_rev(terrio_dir, "" if args.allow_any_rev else EXPECTED_REV)

    root_toml = tomllib.loads((terrio_dir / "Cargo.toml").read_text(encoding="utf-8"))
    crate_dir = terrio_dir / "crates" / "terrio"
    crate_toml = tomllib.loads((crate_dir / "Cargo.toml").read_text(encoding="utf-8"))

    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    # Copy required crate sources, data, build script, and verbatim license/notice files.
    shutil.copytree(crate_dir / "src", out_dir / "src")
    if (crate_dir / "data").exists():
        shutil.copytree(crate_dir / "data", out_dir / "data")
    shutil.copy2(crate_dir / "build.rs", out_dir / "build.rs")
    shutil.copy2(crate_dir / "LICENSE", out_dir / "LICENSE")
    shutil.copy2(crate_dir / "NOTICE", out_dir / "NOTICE")

    # Write attribution README and flattened Cargo.toml.
    (out_dir / "README.md").write_text(render_readme(rev), encoding="utf-8", newline="\n")
    manifest_text = build_cargo_toml(root_toml, crate_toml, rev)
    (out_dir / "Cargo.toml").write_text(manifest_text, encoding="utf-8", newline="\n")

    print(f"Staged {CRATE_NAME} {CRATE_VERSION} from terrio@{rev[:10]} -> {out_dir}")


if __name__ == "__main__":
    main()
