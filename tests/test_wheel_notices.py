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

TERRIO_LICENSE_SHA256 = "8db77fb539206f27b25c64d54125f6563bd2d69378e91cd3c7b12a715abf3c2e"
TERRIO_NOTICE_SHA256 = "db8aa17892c9dc96640b71b9372947c4f3047dfd41d886c0f65efda1f283372c"

EXPECTED_WHEEL_LICENSES = (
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
)


def _load_build_wheels():
    spec = importlib.util.spec_from_file_location("taudem_fast_build_wheels", BUILD_WHEELS_SCRIPT)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"Unable to load {BUILD_WHEELS_SCRIPT}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _write_dummy_release_assets(assets_dir: Path, version: str, *, include_new_notices: bool) -> None:
    base_members: list[tuple[str, bytes]] = [
        ("LICENSE", (ROOT / "LICENSE").read_bytes()),
        ("UPSTREAM-LICENSE.txt", (ROOT / "license.txt").read_bytes()),
        ("SOURCE.txt", f"TauDEM-fast {version}\nRevision deadbeef\n".encode("utf-8")),
    ]
    if include_new_notices:
        base_members.extend(
            [
                ("license.txt", (ROOT / "license.txt").read_bytes()),
                ("THIRD_PARTY_NOTICES.md", (ROOT / "THIRD_PARTY_NOTICES.md").read_bytes()),
                (
                    "licenses/taudem-fast-terrio/LICENSE",
                    (ROOT / "licenses" / "taudem-fast-terrio" / "LICENSE").read_bytes(),
                ),
                (
                    "licenses/taudem-fast-terrio/NOTICE",
                    (ROOT / "licenses" / "taudem-fast-terrio" / "NOTICE").read_bytes(),
                ),
            ]
        )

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

    sums_lines = []
    for archive in (win_archive, linux_archive):
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        sums_lines.append(f"{digest}  {archive.name}")
    (assets_dir / "SHA256SUMS").write_text("\n".join(sums_lines) + "\n", encoding="ascii")


class WheelNoticesTests(unittest.TestCase):
    def _assert_wheel_notices(self, wheel_path: Path, version: str) -> None:
        self.assertTrue(wheel_path.is_file(), f"Missing wheel: {wheel_path}")
        dist_info = f"taudem_fast-{version}.dist-info"
        with zipfile.ZipFile(wheel_path) as zf:
            names = set(zf.namelist())
            for rel_path, repo_path in EXPECTED_WHEEL_LICENSES:
                member = f"{dist_info}/licenses/{rel_path}"
                self.assertIn(member, names, f"{wheel_path.name} missing {member}")
                self.assertEqual(
                    zf.read(member),
                    repo_path.read_bytes(),
                    f"Byte mismatch for {member} in {wheel_path.name}",
                )

            # Root GPL-3.0 LICENSE and nested taudem-fast-terrio MIT LICENSE must stay distinct.
            self.assertNotEqual(
                zf.read(f"{dist_info}/licenses/LICENSE"),
                zf.read(f"{dist_info}/licenses/licenses/taudem-fast-terrio/LICENSE"),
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
        terrio_license = ROOT / "licenses" / "taudem-fast-terrio" / "LICENSE"
        terrio_notice = ROOT / "licenses" / "taudem-fast-terrio" / "NOTICE"
        self.assertTrue(terrio_license.is_file())
        self.assertTrue(terrio_notice.is_file())
        self.assertEqual(
            hashlib.sha256(terrio_license.read_bytes()).hexdigest(),
            TERRIO_LICENSE_SHA256,
        )
        self.assertEqual(
            hashlib.sha256(terrio_notice.read_bytes()).hexdigest(),
            TERRIO_NOTICE_SHA256,
        )

        notices_md = (ROOT / "THIRD_PARTY_NOTICES.md").read_text(encoding="utf-8")
        tarboton_pos = notices_md.index("David Tarboton, Utah State University")
        terrio_pos = notices_md.index("taudem-fast-terrio")
        self.assertLess(tarboton_pos, terrio_pos)
        for expected in (
            "GPL-3.0-only",
            "Qiusheng Wu and Terrio contributors",
            "MIT AND MPL-2.0 AND Apache-2.0",
            "geotiff",
            "parquet",
            "licenses/taudem-fast-terrio/LICENSE",
            "licenses/taudem-fast-terrio/NOTICE",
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
