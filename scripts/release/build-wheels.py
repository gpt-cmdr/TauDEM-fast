#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Wrap verified release archives into PyPI wheels for ``taudem-fast``.

Usage: python -I scripts/release/build-wheels.py <release-assets-dir> <out-dir>

The wheels contain the exact executables from the release archives (checked
against SHA256SUMS first), installed as scripts, plus the small ``taudem_fast``
Python package that locates them. Nothing is compiled here.

- Windows: ``taudem-fast-<v>-x86_64-pc-windows-msvc.zip`` -> ``win_amd64``.
- Linux: ``taudem-fast-<v>-x86_64-unknown-linux-musl.tar.gz`` -> tagged both
  ``manylinux_2_17_x86_64`` and ``musllinux_1_1_x86_64``. The executable is
  statically linked (``build-release.sh`` rejects an ELF interpreter or any
  shared-library dependency), so it runs on glibc and musl systems alike.

No sdist is built: other platforms have no binary, and the commanders only
require this package on Windows x64 and Linux x86_64.
"""

from __future__ import annotations

import base64
import hashlib
import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path, PurePosixPath

NAME = "taudem-fast"
DIST = "taudem_fast"
ROOT = Path(__file__).resolve().parents[2]
PKG = ROOT / "python" / "taudem_fast"
FIXED_TIME = (2026, 1, 1, 0, 0, 0)

# (path inside <dist-info>/licenses/ and release archives, repository source path)
LICENSE_FILES: tuple[tuple[str, Path], ...] = (
    ("LICENSE", ROOT / "LICENSE"),
    ("UPSTREAM-LICENSE.txt", ROOT / "license.txt"),
    ("license.txt", ROOT / "license.txt"),
    ("THIRD_PARTY_NOTICES.md", ROOT / "THIRD_PARTY_NOTICES.md"),
    (
        "licenses/taudem-fast-terrio/LICENSE",
        ROOT / "licenses" / "taudem-fast-terrio" / "LICENSE",
    ),
    (
        "licenses/taudem-fast-terrio/NOTICE",
        ROOT / "licenses" / "taudem-fast-terrio" / "NOTICE",
    ),
    (
        "licenses/lz4_flex-0.14.2/LICENSE",
        ROOT / "licenses" / "lz4_flex-0.14.2" / "LICENSE",
    ),
    (
        "licenses/snap-1.1.2/COPYING",
        ROOT / "licenses" / "snap-1.1.2" / "COPYING",
    ),
    (
        "licenses/arrow-59.3.3/NOTICE.txt",
        ROOT / "licenses" / "arrow-59.3.3" / "NOTICE.txt",
    ),
    (
        "licenses/arrow-array-59.3.3/LICENSE-MIT",
        ROOT / "licenses" / "arrow-array-59.3.3" / "LICENSE-MIT",
    ),
    (
        "licenses/brotli-8.0.4/LICENSE.BSD-3-Clause",
        ROOT / "licenses" / "brotli-8.0.4" / "LICENSE.BSD-3-Clause",
    ),
    (
        "licenses/brotli-8.0.4/LICENSE.MIT",
        ROOT / "licenses" / "brotli-8.0.4" / "LICENSE.MIT",
    ),
    (
        "licenses/encoding_rs-0.8.44/COPYRIGHT",
        ROOT / "licenses" / "encoding_rs-0.8.44" / "COPYRIGHT",
    ),
    (
        "licenses/encoding_rs-0.8.44/LICENSE-WHATWG",
        ROOT / "licenses" / "encoding_rs-0.8.44" / "LICENSE-WHATWG",
    ),
    (
        "licenses/jpeg-encoder-0.7.1/LICENSE-IJG",
        ROOT / "licenses" / "jpeg-encoder-0.7.1" / "LICENSE-IJG",
    ),
)

TARGETS = {
    "x86_64-pc-windows-msvc": ("zip", "taudem-fast.exe", ["win_amd64"]),
    "x86_64-unknown-linux-musl": (
        "tar.gz",
        "taudem-fast",
        ["manylinux_2_17_x86_64", "manylinux2014_x86_64", "musllinux_1_1_x86_64"],
    ),
}


def cargo_version() -> str:
    text = (ROOT / "rust" / "Cargo.toml").read_text(encoding="utf-8")
    return re.search(r'^version\s*=\s*"([^"]+)"', text, re.M).group(1)


def check_sums(assets: Path) -> None:
    for line in (assets / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split()
        name = name.lstrip("*")
        if (assets / name).exists():
            actual = hashlib.sha256((assets / name).read_bytes()).hexdigest()
            if actual != digest:
                sys.exit(f"checksum mismatch: {name}")


def _normalize_member_name(name: str) -> str:
    return PurePosixPath(name.replace("\\", "/")).as_posix()


def read_member(archive: Path, kind: str, member: str) -> dict[str, bytes]:
    required = {member, "LICENSE", "UPSTREAM-LICENSE.txt", "SOURCE.txt"}
    wanted = required | {rel for rel, _ in LICENSE_FILES}
    out: dict[str, bytes] = {}
    seen: dict[str, str] = {}
    if kind == "zip":
        with zipfile.ZipFile(archive) as z:
            for zi in z.infolist():
                if not zi.is_dir():
                    norm = _normalize_member_name(zi.filename)
                    if norm in seen:
                        sys.exit(
                            f"{archive.name}: duplicate normalized member {norm!r} "
                            f"({seen[norm]!r} and {zi.filename!r})"
                        )
                    seen[norm] = zi.filename
                    if norm in wanted:
                        out[norm] = z.read(zi)
    else:
        with tarfile.open(archive) as t:
            for m in t.getmembers():
                if m.isfile():
                    norm = _normalize_member_name(m.name)
                    if norm in seen:
                        sys.exit(
                            f"{archive.name}: duplicate normalized member {norm!r} "
                            f"({seen[norm]!r} and {m.name!r})"
                        )
                    seen[norm] = m.name
                    if norm in wanted:
                        extracted = t.extractfile(m)
                        if extracted is not None:
                            out[norm] = extracted.read()
    missing = required - out.keys()
    if missing:
        sys.exit(f"{archive.name}: missing {sorted(missing)}")
    for rel, repo_path in LICENSE_FILES:
        if rel not in out:
            out[rel] = repo_path.read_bytes()
    return out


def record_line(path: str, data: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return f"{path},sha256={digest},{len(data)}"


def metadata(version: str) -> bytes:
    readme = (ROOT / "python" / "README.md").read_text(encoding="utf-8")
    license_headers = "\n".join(f"License-File: {rel}" for rel, _ in LICENSE_FILES)
    head = f"""Metadata-Version: 2.4
Name: {NAME}
Version: {version}
Summary: Fast Rust port of TauDEM by David Tarboton, Utah State University (taudem-fast executable)
Author: William M. Katzenmeyer
Home-page: https://github.com/gpt-cmdr/TauDEM-fast
Project-URL: Source, https://github.com/gpt-cmdr/TauDEM-fast
Project-URL: Releases, https://github.com/gpt-cmdr/TauDEM-fast/releases
Project-URL: Upstream TauDEM, https://github.com/dtarb/TauDEM
License-Expression: GPL-3.0-only
{license_headers}
Keywords: hydrology,DEM,TauDEM,watershed,delineation,flow-direction,GIS
Classifier: Development Status :: 4 - Beta
Classifier: Intended Audience :: Science/Research
Classifier: Operating System :: Microsoft :: Windows
Classifier: Operating System :: POSIX :: Linux
Classifier: Programming Language :: Rust
Classifier: Topic :: Scientific/Engineering :: GIS
Classifier: Topic :: Scientific/Engineering :: Hydrology
Requires-Python: >=3.8
Description-Content-Type: text/markdown

"""
    return (head + readme).encode("utf-8")


def build(target: str, assets: Path, out: Path, version: str) -> Path:
    kind, exe, tags = TARGETS[target]
    archive = assets / f"taudem-fast-v{version}-{target}.{kind}"
    files = read_member(archive, kind, exe)
    plat = ".".join(tags)
    wheel_name = f"{DIST}-{version}-py3-none-{plat}.whl"
    info = f"{DIST}-{version}.dist-info"
    entries: list[tuple[str, bytes, int]] = []
    for src in sorted(PKG.iterdir()):
        if src.is_file() and src.suffix in {".py", ".typed"}:
            data = src.read_bytes()
            if src.name == "__init__.py":
                data = re.sub(rb'__version__ = "[^"]+"', f'__version__ = "{version}"'.encode(), data)
            entries.append((f"taudem_fast/{src.name}", data, 0o644))
    entries.append((f"{DIST}-{version}.data/scripts/{exe}", files[exe], 0o755))
    for rel, _ in LICENSE_FILES:
        entries.append((f"{info}/licenses/{rel}", files[rel], 0o644))
    entries.append((f"{info}/SOURCE.txt", files["SOURCE.txt"], 0o644))
    entries.append((f"{info}/METADATA", metadata(version), 0o644))
    wheel_meta = "Wheel-Version: 1.0\nGenerator: taudem-fast build-wheels.py\nRoot-Is-Purelib: false\n"
    wheel_meta += "".join(f"Tag: py3-none-{t}\n" for t in tags)
    entries.append((f"{info}/WHEEL", wheel_meta.encode(), 0o644))
    record = "\n".join(record_line(p, d) for p, d, _ in entries) + f"\n{info}/RECORD,,\n"
    entries.append((f"{info}/RECORD", record.encode(), 0o644))

    out.mkdir(parents=True, exist_ok=True)
    path = out / wheel_name
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for name, data, mode in entries:
            zi = zipfile.ZipInfo(name, FIXED_TIME)
            zi.external_attr = (0o100000 | mode) << 16
            zi.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(zi, data)
    return path


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(__doc__.split("\n\n")[1])
    assets, out = Path(sys.argv[1]), Path(sys.argv[2])
    version = cargo_version()
    check_sums(assets)
    for target in TARGETS:
        print(build(target, assets, out, version))


if __name__ == "__main__":
    main()
