# SPDX-License-Identifier: GPL-3.0-only
"""Unit tests for third-party license and notice bundling in TauDEM-fast wheels."""

from __future__ import annotations

import base64
import hashlib
import importlib.util
import io
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
BUILD_WHEELS_SCRIPT = ROOT / "scripts" / "release" / "build-wheels.py"

VENDORED_LICENSE_SHA256: tuple[tuple[str, str], ...] = (
    (
        "licenses/taudem-fast-terrio/LICENSE",
        "8db77fb539206f27b25c64d54125f6563bd2d69378e91cd3c7b12a715abf3c2e",
    ),
    (
        "licenses/taudem-fast-terrio/NOTICE",
        "db8aa17892c9dc96640b71b9372947c4f3047dfd41d886c0f65efda1f283372c",
    ),
    (
        "licenses/lz4_flex-0.14.2/LICENSE",
        "0982c33390159842ecce8e9d6ce2e5e39961fe0e0ffbb2eec39c9ba46db6db10",
    ),
    (
        "licenses/snap-1.1.2/COPYING",
        "7ca1297d23644e30bd489193a82a33f324e5fe33f25df4195649b91b883df967",
    ),
    (
        "licenses/arrow-59.3.3/NOTICE.txt",
        "e5b198d7f809311723889814d99a92f808c69e89a847efa7a7b65270f5fdeae6",
    ),
    (
        "licenses/arrow-array-59.3.3/LICENSE-MIT",
        "a01a418b6ffb1de8f4c3814e386b35e1a93a14529b68f17d286550f355b298e1",
    ),
    (
        "licenses/brotli-8.0.4/LICENSE.BSD-3-Clause",
        "c0c56f26d9c051cac4d200c34c84e7ae9aaa853e01a982a1df08b09931e518ae",
    ),
    (
        "licenses/brotli-8.0.4/LICENSE.MIT",
        "3d180008e36922a4e8daec11c34c7af264fed5962d07924aea928c38e8663c94",
    ),
    (
        "licenses/encoding_rs-0.8.44/COPYRIGHT",
        "11789f45bb180841cd362a5eee6789c68ddb573a11105e30768c308a6add0190",
    ),
    (
        "licenses/encoding_rs-0.8.44/LICENSE-WHATWG",
        "838118388fe5c2e7f1dbbaeed13e1c7f3ebf88be91319c7c1d77c18e987d1a50",
    ),
    (
        "licenses/jpeg-encoder-0.7.1/LICENSE-IJG",
        "a21e92ec88aefc6823f0c51994783571a849e8d9b43d9ade61ec9d886776721e",
    ),
)

EXPECTED_WHEEL_LICENSES: tuple[tuple[str, Path], ...] = (
    ("LICENSE", ROOT / "LICENSE"),
    ("UPSTREAM-LICENSE.txt", ROOT / "license.txt"),
    ("license.txt", ROOT / "license.txt"),
    ("THIRD_PARTY_NOTICES.md", ROOT / "THIRD_PARTY_NOTICES.md"),
    *(
        (rel_path, ROOT / Path(rel_path))
        for rel_path, _ in VENDORED_LICENSE_SHA256
    ),
)


def _load_build_wheels():
    spec = importlib.util.spec_from_file_location("taudem_fast_build_wheels", BUILD_WHEELS_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Unable to load {BUILD_WHEELS_SCRIPT}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _write_sha256sums(assets_dir: Path, archives: tuple[Path, ...]) -> None:
    sums_lines = []
    for archive in archives:
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        sums_lines.append(f"{digest}  {archive.name}")
    (assets_dir / "SHA256SUMS").write_text("\n".join(sums_lines) + "\n", encoding="ascii")


def _write_dummy_release_assets(assets_dir: Path, version: str, *, include_new_notices: bool) -> None:
    base_members: list[tuple[str, bytes]] = [
        ("LICENSE", (ROOT / "LICENSE").read_bytes()),
        ("UPSTREAM-LICENSE.txt", (ROOT / "license.txt").read_bytes()),
        ("SOURCE.txt", f"TauDEM-fast {version}\nRevision deadbeef\n".encode("utf-8")),
    ]
    if include_new_notices:
        for rel_path, repo_path in EXPECTED_WHEEL_LICENSES:
            if rel_path not in {"LICENSE", "UPSTREAM-LICENSE.txt"}:
                base_members.append((rel_path, repo_path.read_bytes()))

    win_archive = assets_dir / f"taudem-fast-v{version}-x86_64-pc-windows-msvc.zip"
    with zipfile.ZipFile(win_archive, "w", zipfile.ZIP_DEFLATED) as zf:
        for arc_name, payload in [*base_members, ("taudem-fast.exe", b"MZ-dummy-taudem-fast-win64")]:
            zf.writestr(arc_name, payload)

    linux_archive = assets_dir / f"taudem-fast-v{version}-x86_64-unknown-linux-musl.tar.gz"
    with tarfile.open(linux_archive, "w:gz") as tf:
        for arc_name, payload in [*base_members, ("taudem-fast", b"\x7fELF-dummy-taudem-fast-linux64")]:
            # Prefix with './' to exercise tar path normalization in read_member().
            info = tarfile.TarInfo(f"./{arc_name}")
            info.size = len(payload)
            info.mode = 0o755 if arc_name == "taudem-fast" else 0o644
            tf.addfile(info, io.BytesIO(payload))

    _write_sha256sums(assets_dir, (win_archive, linux_archive))


class WheelNoticesTests(unittest.TestCase):
    def _assert_wheel_notices(self, wheel_path: Path, version: str) -> None:
        self.assertTrue(wheel_path.is_file(), f"Missing wheel: {wheel_path}")
        dist_info = f"taudem_fast-{version}.dist-info"
        with zipfile.ZipFile(wheel_path) as zf:
            names = set(zf.namelist())
            for rel_path, repo_path in EXPECTED_WHEEL_LICENSES:
                member = f"{dist_info}/licenses/{rel_path}"
                self.assertIn(member, names, f"{wheel_path.name} missing {member}")
                raw_member = zf.read(member)
                raw_member.decode("utf-8")
                self.assertEqual(
                    raw_member,
                    repo_path.read_bytes(),
                    f"Byte mismatch for {member} in {wheel_path.name}",
                )

            # Root GPL-3.0 LICENSE and nested dependency LICENSE files must stay distinct.
            self.assertNotEqual(
                zf.read(f"{dist_info}/licenses/LICENSE"),
                zf.read(f"{dist_info}/licenses/licenses/taudem-fast-terrio/LICENSE"),
            )
            self.assertNotEqual(
                zf.read(f"{dist_info}/licenses/LICENSE"),
                zf.read(f"{dist_info}/licenses/licenses/lz4_flex-0.14.2/LICENSE"),
            )

            metadata_text = zf.read(f"{dist_info}/METADATA").decode("utf-8")
            for rel_path, _ in EXPECTED_WHEEL_LICENSES:
                self.assertIn(f"License-File: {rel_path}\n", metadata_text)

            try:
                from packaging.metadata import Metadata
            except ImportError:
                Metadata = None
            if Metadata is not None:
                parsed = Metadata.from_email(metadata_text, validate=True)
                self.assertEqual(
                    list(parsed.license_files or ()),
                    [rel_path for rel_path, _ in EXPECTED_WHEEL_LICENSES],
                )

            record_path = f"{dist_info}/RECORD"
            record_lines = zf.read(record_path).decode("utf-8").splitlines()
            recorded_paths: set[str] = set()
            for line in record_lines:
                entry_path, digest_col, size_col = line.split(",")
                recorded_paths.add(entry_path)
                if entry_path == record_path:
                    self.assertEqual(digest_col, "")
                    self.assertEqual(size_col, "")
                else:
                    raw = zf.read(entry_path)
                    expected_b64 = (
                        base64.urlsafe_b64encode(hashlib.sha256(raw).digest())
                        .rstrip(b"=")
                        .decode("ascii")
                    )
                    self.assertEqual(digest_col, f"sha256={expected_b64}")
                    self.assertEqual(size_col, str(len(raw)))
            self.assertEqual(recorded_paths, names)

    def test_repo_third_party_notice_files(self) -> None:
        for rel_path, expected_sha256 in VENDORED_LICENSE_SHA256:
            path = ROOT / Path(rel_path)
            self.assertTrue(path.is_file(), f"Missing vendored notice file: {rel_path}")
            raw = path.read_bytes()
            self.assertNotIn(b"\r", raw, f"{rel_path} must retain LF line endings")
            raw.decode("utf-8")
            self.assertEqual(
                hashlib.sha256(raw).hexdigest(),
                expected_sha256,
                f"SHA-256 mismatch for {rel_path}",
            )

        notices_md = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        tarboton_pos = notices_md.index("David Tarboton, Utah State University")
        terrio_pos = notices_md.index("taudem-fast-terrio")
        self.assertLess(tarboton_pos, terrio_pos)
        for expected in (
            "GPL-3.0-only",
            "Qiusheng Wu and Terrio contributors",
            "MIT AND MPL-2.0 AND Apache-2.0",
            "Always-enabled capabilities",
            "not gated by `geotiff` or `parquet`",
            "terrio-crs",
            "datum_anchor_epochs.tsv",
            "PROJ `9.9.0`",
            "Copyright (c) 2005 David Schultz <das@FreeBSD.ORG>",
            "Rich Felker, et al.",
            "GeoJSON and Shapefile vector I/O",
            "geotiff",
            "parquet",
            "pointcloud",
            "The Snappy-Rust Authors",
            "Pascal Seitz",
            *(rel_path for rel_path, _ in VENDORED_LICENSE_SHA256),
        ):
            self.assertIn(expected, notices_md)

        readme_md = (ROOT / "README.md").read_text(encoding="utf-8")
        self.assertIn("THIRD_PARTY_NOTICES.md", readme_md)
        self.assertIn("licenses/taudem-fast-terrio/", readme_md)

    def test_build_wheels_bundles_notices_from_release_archives(self) -> None:
        build_wheels = _load_build_wheels()
        version = build_wheels.cargo_version()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            assets_dir = tmp_path / "assets"
            wheels_dir = tmp_path / "wheels"
            assets_dir.mkdir()
            _write_dummy_release_assets(assets_dir, version, include_new_notices=True)

            env = dict(os.environ)
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            proc = subprocess.run(
                [sys.executable, "-I", "-B", str(BUILD_WHEELS_SCRIPT), str(assets_dir), str(wheels_dir)],
                cwd=str(ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=f"stdout={proc.stdout}\nstderr={proc.stderr}")

            wheels = sorted(wheels_dir.glob("*.whl"))
            self.assertEqual(len(wheels), 2)
            for whl in wheels:
                self._assert_wheel_notices(whl, version)

    def test_build_wheels_populates_notices_from_repo_for_legacy_archives(self) -> None:
        build_wheels = _load_build_wheels()
        version = build_wheels.cargo_version()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            assets_dir = tmp_path / "assets"
            wheels_dir = tmp_path / "wheels"
            assets_dir.mkdir()
            _write_dummy_release_assets(assets_dir, version, include_new_notices=False)

            build_wheels.check_sums(assets_dir)
            for target in build_wheels.TARGETS:
                whl = build_wheels.build(target, assets_dir, wheels_dir, version)
                self._assert_wheel_notices(whl, version)

    def test_build_wheels_rejects_duplicate_normalized_archive_members(self) -> None:
        build_wheels = _load_build_wheels()
        version = build_wheels.cargo_version()

        # 1. Windows ZIP duplicate via './' prefix and via backslash separator.
        for dup_pair in (
            ("licenses/taudem-fast-terrio/NOTICE", "./licenses/taudem-fast-terrio/NOTICE"),
            ("licenses/snap-1.1.2/COPYING", "licenses\\snap-1.1.2\\COPYING"),
        ):
            with self.subTest(kind="zip", dup_pair=dup_pair), tempfile.TemporaryDirectory() as tmp:
                tmp_path = Path(tmp)
                assets_dir = tmp_path / "assets"
                wheels_dir = tmp_path / "wheels"
                assets_dir.mkdir()
                _write_dummy_release_assets(assets_dir, version, include_new_notices=True)

                win_archive = assets_dir / f"taudem-fast-v{version}-x86_64-pc-windows-msvc.zip"
                linux_archive = assets_dir / f"taudem-fast-v{version}-x86_64-unknown-linux-musl.tar.gz"
                with zipfile.ZipFile(win_archive, "a", zipfile.ZIP_DEFLATED) as zf:
                    dup_info = zipfile.ZipInfo("placeholder", (2026, 1, 1, 0, 0, 0))
                    dup_info.filename = dup_pair[1]
                    dup_info.compress_type = zipfile.ZIP_DEFLATED
                    zf.writestr(dup_info, b"conflicting-second-member-bytes\n")
                _write_sha256sums(assets_dir, (win_archive, linux_archive))

                with self.assertRaises(SystemExit) as ctx:
                    build_wheels.build("x86_64-pc-windows-msvc", assets_dir, wheels_dir, version)
                self.assertIn("duplicate normalized member", str(ctx.exception))
                self.assertFalse(list(wheels_dir.glob("*.whl")))

                env = dict(os.environ)
                env["PYTHONDONTWRITEBYTECODE"] = "1"
                proc = subprocess.run(
                    [sys.executable, "-I", "-B", str(BUILD_WHEELS_SCRIPT), str(assets_dir), str(wheels_dir)],
                    cwd=str(ROOT),
                    env=env,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertNotEqual(proc.returncode, 0)
                self.assertIn("duplicate normalized member", proc.stderr)

        # 2. Linux tar.gz duplicate ('licenses/...' alongside './licenses/...').
        with self.subTest(kind="tar.gz"), tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            assets_dir = tmp_path / "assets"
            wheels_dir = tmp_path / "wheels"
            assets_dir.mkdir()
            _write_dummy_release_assets(assets_dir, version, include_new_notices=True)

            win_archive = assets_dir / f"taudem-fast-v{version}-x86_64-pc-windows-msvc.zip"
            linux_archive = assets_dir / f"taudem-fast-v{version}-x86_64-unknown-linux-musl.tar.gz"

            existing_members: list[tuple[str, bytes, int]] = []
            with tarfile.open(linux_archive, "r:gz") as tf:
                for member in tf.getmembers():
                    if member.isfile():
                        extracted = tf.extractfile(member)
                        assert extracted is not None
                        existing_members.append((member.name, extracted.read(), member.mode))

            with tarfile.open(linux_archive, "w:gz") as tf:
                for name, payload, mode in [
                    *existing_members,
                    ("licenses/taudem-fast-terrio/NOTICE", b"conflicting-second-tar-member\n", 0o644),
                ]:
                    info = tarfile.TarInfo(name)
                    info.size = len(payload)
                    info.mode = mode
                    tf.addfile(info, io.BytesIO(payload))
            _write_sha256sums(assets_dir, (win_archive, linux_archive))

            with self.assertRaises(SystemExit) as ctx:
                build_wheels.build("x86_64-unknown-linux-musl", assets_dir, wheels_dir, version)
            self.assertIn("duplicate normalized member", str(ctx.exception))
            self.assertFalse(list(wheels_dir.glob("*.whl")))

            env = dict(os.environ)
            env["PYTHONDONTWRITEBYTECODE"] = "1"
            proc = subprocess.run(
                [sys.executable, "-I", "-B", str(BUILD_WHEELS_SCRIPT), str(assets_dir), str(wheels_dir)],
                cwd=str(ROOT),
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("duplicate normalized member", proc.stderr)

    def test_release_packaging_scripts_include_third_party_notices(self) -> None:
        ps1_text = (ROOT / "scripts" / "release" / "build-release.ps1").read_text(encoding="utf-8")
        sh_bytes = (ROOT / "scripts" / "release" / "build-release.sh").read_bytes()
        self.assertNotIn(b"\r", sh_bytes, "build-release.sh must retain LF line endings")
        sh_text = sh_bytes.decode("utf-8")

        for rel_path, _ in EXPECTED_WHEEL_LICENSES:
            self.assertIn(rel_path, ps1_text)
            self.assertIn(rel_path, sh_text)


if __name__ == "__main__":
    unittest.main()
