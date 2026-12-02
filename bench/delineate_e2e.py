#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""End-to-end parity and timing harness for `taudem-fast delineate` (WP-D5).

Runs, on one DEM:

(a) the legacy `taudem-delineate` stage: the MPI command chain that
    fim-commander's ``build_taudem_commands`` plans (C++ TauDEM at N ranks, or
    the separate taudem-fast commands with ``--legacy rs``), then
    ``read_taudem_outputs`` and ``write_delineation_artifacts`` exactly as
    ``execute_taudem`` calls them;
(b) ``taudem-fast delineate --write-native-rasters``;

and compares every output with the existing gates:

* native rasters (filled_dem, d8, d8_slope, d8_area_cells, d8_area_checked,
  stream_mask, original_strahler_order, catchment_labels): identical dtype,
  nodata value, nodata mask and bits;
* stream_tree.dat and stream_coordinates.dat: byte-identical;
  streams.shp/.shx byte-identical, streams.dbf identical after its header date;
* the four COGs: ``cog_compare.py`` (full resolution and every overview bit for
  bit, COG validity, creation profile);
* subcatchments/streams/outlets GeoParquet and qa.json:
  ``polygonize_parity.compare`` (canonical polygon gate, dtypes, CRS, qa.json
  byte for byte).

Use the venv pinned to fim-commander's taudem-stage lock (the ``polygonize`` extra
of pyproject.toml, plus rio-cogeo). Example:

    python delineate_e2e.py --rs taudem-fast.exe --fim-delineate delineate.py --work DIR \\
        --cpp-dir "C:/Program Files/TauDEM/TauDEM5Exe" \\
        case --dem terrain.tif --name springcreek --stream-area-sqmi 0.5 --aoi --repeat 3

    python delineate_e2e.py ... testdata <TauDEM-Test-Data>

Results: ``<work>/<name>/result.json`` and a summary table on stdout.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import rasterio
from rasterio.windows import Window

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cog_compare  # noqa: E402
import polygonize_parity  # noqa: E402

NATIVE_RASTERS = (
    "filled_dem.tif",
    "d8.tif",
    "d8_slope.tif",
    "d8_area_cells.tif",
    "d8_area_checked.tif",
    "stream_mask.tif",
    "original_strahler_order.tif",
    "catchment_labels.tif",
)
NATIVE_TEXT = ("stream_tree.dat", "stream_coordinates.dat")
DINF_RASTERS = ("dinf.tif", "dinf_slope.tif", "dinf_area.tif", "dinf_area_checked.tif")
STRIP = 1024


def cell_area_sqft(dem: Path) -> float:
    """``execute_taudem``'s ``spacing**2``."""
    with rasterio.open(dem) as source:
        _, factor = source.crs.linear_units_factor
        spacing = abs(source.transform.a) * (factor / 0.3048)
    return spacing**2


def mpiexec() -> str:
    found = os.environ.get("MPIEXEC") or shutil.which("mpiexec")
    if found:
        return found
    default = Path(r"C:\Program Files\Microsoft MPI\Bin\mpiexec.exe")
    if default.exists():
        return str(default)
    raise SystemExit("mpiexec not found; set MPIEXEC")


def legacy_commands(delineate, args, dem: Path, out: Path) -> list[list[str]]:
    request = SimpleNamespace(
        params={
            "burn_depth_ft": 0,
            "edge_contamination_check": not args.no_edge_check,
            "stream_area_sqmi": args.stream_area_sqmi,
            "mpi_ranks": args.ranks,
            "flow_direction_method": args.flow_direction_method,
        }
    )
    planned = delineate.build_taudem_commands(
        request, dem.as_posix(), out.as_posix(), cell_area_sqft=cell_area_sqft(dem)
    )
    commands = []
    for argv in planned:
        assert argv[:3] == ("mpiexec", "-n", str(args.ranks)), argv
        tool, rest = argv[3], list(argv[4:])
        if args.legacy == "cpp":
            executable = f"{tool}.exe" if os.name == "nt" else tool
            commands.append([mpiexec(), "-n", str(args.ranks), str(Path(args.cpp_dir).resolve() / executable), *rest])
        else:
            extra = ["--emulate-ranks", str(args.ranks)] if tool == "streamnet" else []
            commands.append([args.rs, tool, *rest, *extra, "--mode", "in-memory"])
    return commands


def run_legacy(delineate, args, dem: Path, root: Path, parent, subject) -> dict:
    out = root / "legacy"
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    timings = {}
    for argv in legacy_commands(delineate, args, dem, out):
        name = Path(argv[3] if args.legacy == "cpp" else argv[1]).stem.lower()
        start = time.perf_counter()
        done = subprocess.run(argv, cwd=out, capture_output=True, text=True)
        timings[name] = timings.get(name, 0.0) + time.perf_counter() - start
        if done.returncode:
            raise RuntimeError(f"{argv} exited {done.returncode}: {done.stdout[-2000:]} {done.stderr[-2000:]}")
    # write_delineation_artifacts replaces the native filled DEM with its COG.
    natives = root / "legacy_native"
    if natives.exists():
        shutil.rmtree(natives)
    natives.mkdir()
    shutil.copy(out / "filled_dem.tif", natives / "filled_dem.tif")
    start = time.perf_counter()
    outputs = delineate.read_taudem_outputs(out, flow_direction_method=args.flow_direction_method)
    timings["read_taudem_outputs"] = time.perf_counter() - start
    start = time.perf_counter()
    delineate.write_delineation_artifacts(
        outputs,
        out,
        edge_check_enabled=not args.no_edge_check,
        parent_domain=parent,
        subject_area=subject,
    )
    timings["write_delineation_artifacts"] = time.perf_counter() - start
    timings["total"] = sum(v for k, v in timings.items())
    return timings


def run_rust(args, dem: Path, root: Path, parent: Path | None, subject: Path | None, tag: str = "") -> dict:
    out, natives = root / f"rust{tag}", root / f"rust{tag}_native"
    for d in (out, natives):
        if d.exists():
            shutil.rmtree(d)
    receipt = root / f"receipt{tag}.json"
    argv = [
        args.rs, "delineate", "-z", str(dem), "--out", str(out),
        "--stream-area-sqmi", repr(args.stream_area_sqmi), "--emulate-ranks", str(args.ranks),
        "--flow-direction-method", args.flow_direction_method,
        "--write-native-rasters", str(natives), "--receipt-json", str(receipt),
    ]
    if args.no_edge_check:
        argv.append("--no-edge-check")
    if parent is not None:
        argv += ["--parent-domain", str(parent)]
    if subject is not None:
        argv += ["--subject-area", str(subject)]
    argv += args.rs_arg or []
    start = time.perf_counter()
    done = subprocess.run(argv, capture_output=True, text=True)
    wall = time.perf_counter() - start
    if done.returncode:
        raise RuntimeError(f"taudem-fast delineate failed: {done.stdout[-3000:]} {done.stderr[-3000:]}")
    return {"wall": wall, "receipt": json.loads(receipt.read_text()), "stdout": done.stdout}


# --------------------------------------------------------------------------
# Comparisons
# --------------------------------------------------------------------------


def compare_raster(a: Path, b: Path, notes: list[str]) -> list[str]:
    """Bits, nodata masks and metadata. In d8_slope a zero's sign is a note:
    C++ D8FlowDir under MPI writes -0.0 or 0.0 for some flat cells from run to
    run (Logan at 8 ranks: 0 to 21 cells between repeated C++ runs)."""
    problems = []
    signed_zero = a.name == "d8_slope.tif"
    zeros = 0
    with rasterio.open(a) as ra, rasterio.open(b) as rb:
        if ra.shape != rb.shape or ra.dtypes != rb.dtypes:
            return [f"{a.name}: shape/dtype {rb.shape} {rb.dtypes} != {ra.shape} {ra.dtypes}"]
        if ra.nodata != rb.nodata:
            problems.append(f"{a.name}: nodata {rb.nodata} != {ra.nodata}")
        if ra.transform != rb.transform or ra.crs != rb.crs:
            problems.append(f"{a.name}: georeferencing differs")
        height, width = ra.shape
        differ = masks = 0
        for row in range(0, height, STRIP):
            window = Window(0, row, width, min(STRIP, height - row))
            x, y = ra.read(1, window=window, masked=True), rb.read(1, window=window, masked=True)
            mx, my = np.ma.getmaskarray(x), np.ma.getmaskarray(y)
            masks += int(np.count_nonzero(mx != my))
            raw_x, raw_y = x.data, y.data
            view = {1: np.uint8, 2: np.uint16, 4: np.uint32, 8: np.uint64}[raw_x.dtype.itemsize]
            ne = raw_x.view(view) != raw_y.view(view)
            if signed_zero:
                both_zero = (raw_x == 0) & (raw_y == 0)
                zeros += int(np.count_nonzero(ne & both_zero))
                ne &= ~both_zero
            differ += int(np.count_nonzero(ne))
        if zeros:
            notes.append(f"{a.name}: {zeros} cells differ only in the sign of zero (C++ MPI nondeterminism)")
        if masks or differ:
            problems.append(f"{a.name}: {differ} cells differ in bits, {masks} nodata-mask mismatches")
    return problems


def compare_natives(legacy: Path, legacy_native: Path, rust_native: Path, notes: list[str], method: str) -> tuple[list[str], dict]:
    problems, status = [], {}
    for name in NATIVE_RASTERS + (DINF_RASTERS if method == "dinfinity" else ()):
        a = (legacy_native if name == "filled_dem.tif" else legacy) / name
        before = len(notes)
        found = compare_raster(a, rust_native / name, notes)
        status[name] = ("EXACT" if len(notes) == before else "EQUAL (+-0)") if not found else "DIFF"
        problems += found
    for name in NATIVE_TEXT:
        same = (legacy / name).read_bytes() == (rust_native / name).read_bytes()
        status[name] = "EXACT" if same else "DIFF"
        if not same:
            problems.append(f"{name} differs")
    for ext in ("shp", "shx"):
        same = (legacy / f"streams.{ext}").read_bytes() == (rust_native / f"streams.{ext}").read_bytes()
        status[f"streams.{ext}"] = "EXACT" if same else "DIFF"
        if not same:
            problems.append(f"streams.{ext} differs")
    # The DBF header carries the write date; compare from the record count.
    # TauDEM 5.3.7's GDAL 2.1 omits the 0x1A end-of-file marker that
    # shapelib and current GDAL write.
    a, b = (legacy / "streams.dbf").read_bytes(), (rust_native / "streams.dbf").read_bytes()
    if a[-1:] != b"" and b[-1:] == b"":
        b = b[:-1]
        notes.append("streams.dbf: the legacy file has no 0x1A end-of-file marker")
    same = a[4:] == b[4:]
    status["streams.dbf"] = "EXACT (after date)" if same else "DIFF"
    if not same:
        problems.append("streams.dbf differs after its date")
    return problems, status


def compare_cogs(legacy: Path, rust: Path, root: Path) -> list[str]:
    report = root / "cog_compare.json"
    code = cog_compare.compare(SimpleNamespace(ref=str(legacy), cog=str(rust), gdal_python=None, json=str(report)))
    data = json.loads(report.read_text())
    problems = []
    for name, entry in data.items():
        bad = [i for i, level in enumerate(entry["overview_levels"]) if level["status"] != "EXACT"]
        if bad:
            problems.append(f"{name}: overview levels {bad} differ")
    if code:
        problems.append("cog_compare reported a full-resolution difference or an invalid COG")
    return problems


def aoi_paths(root: Path, dem: Path):
    with rasterio.open(dem) as source:
        crs = source.crs
    # aoi_frames reads the bounds of case/filled_dem.tif.
    case = root / "aoi_case"
    case.mkdir(parents=True, exist_ok=True)
    shutil.copy(dem, case / "filled_dem.tif")
    parent, subject = polygonize_parity.aoi_frames(case, crs)
    aoi = root / "aoi"
    aoi.mkdir(exist_ok=True)
    parent.to_parquet(aoi / "parent.geoparquet")
    subject.to_file(aoi / "subject.geojson", driver="GeoJSON")
    shutil.rmtree(case)
    return parent, subject, aoi / "parent.geoparquet", aoi / "subject.geojson"


def stage_table(receipt: dict) -> str:
    def heap(s: dict) -> str:
        if s.get("background"):
            return "(background write)"
        return f"{s.get('heap_peak_bytes', 0) / 2**20:.0f}"

    rows = [f"| {s['stage']} | {s['seconds']:.3f} | {heap(s)} |" for s in receipt["stages"]]
    return "| stage | s | heap peak MiB |\n|---|---:|---:|\n" + "\n".join(rows)


def run_one(args, dem: Path, name: str) -> bool:
    dem = dem.resolve()
    delineate = polygonize_parity.load_delineate(args.fim_delineate)
    root = (Path(args.work) / name).resolve()
    root.mkdir(parents=True, exist_ok=True)
    parent = subject = parent_path = subject_path = None
    if args.aoi:
        parent, subject, parent_path, subject_path = aoi_paths(root, dem)
    legacy_runs, rust_runs = [], []
    for i in range(max(1, args.repeat)):
        legacy_runs.append(run_legacy(delineate, args, dem, root, parent, subject))
        rust_runs.append(run_rust(args, dem, root, parent_path, subject_path))
    raster_notes: list[str] = []
    problems, native_status = compare_natives(root / "legacy", root / "legacy_native", root / "rust_native", raster_notes, args.flow_direction_method)
    problems += compare_cogs(root / "legacy", root / "rust", root)
    problems += polygonize_parity.compare(root / "legacy", root / "legacy", root / "rust")
    notes = raster_notes + sorted(polygonize_parity.NOTES)
    polygonize_parity.NOTES.clear()
    legacy_best = min(legacy_runs, key=lambda t: t["total"])
    rust_best = min(rust_runs, key=lambda r: r["wall"])
    receipt = rust_best["receipt"]
    result = {
        "name": name,
        "dem": str(dem),
        "stream_area_sqmi": args.stream_area_sqmi,
        "ranks": args.ranks,
        "edge_check": not args.no_edge_check,
        "flow_direction_method": args.flow_direction_method,
        "aoi": args.aoi,
        "legacy": args.legacy,
        "rs_args": args.rs_arg or [],
        "problems": problems,
        "notes": notes,
        "native_status": native_status,
        "legacy_best": legacy_best,
        "legacy_runs": [r["total"] for r in legacy_runs],
        "rust_runs": [r["wall"] for r in rust_runs],
        "rust_best_receipt": receipt,
    }
    (root / "result.json").write_text(json.dumps(result, indent=2, default=str))
    status = "ok  " if not problems else "FAIL"
    counts = receipt.get("counts", {})
    print(
        f"{status} {name}: {receipt['grid']['cells']:,} cells, {counts.get('links')} links, "
        f"{counts.get('catchments')} catchments, qa {receipt.get('qa_status')}; "
        f"legacy ({args.legacy}, {args.ranks} ranks) best {legacy_best['total']:.2f} s, "
        f"delineate best {rust_best['wall']:.2f} s ({receipt['mode']}), "
        f"peak {receipt['memory']['process_peak_bytes'] / 2**20:.0f} MiB"
    )
    print("     legacy: " + ", ".join(f"{k} {v:.2f}" for k, v in legacy_best.items()))
    for problem in problems:
        print(f"     {problem}")
    for note in notes:
        print(f"     note: {note}")
    if args.stages:
        print(stage_table(receipt))
    return not problems


def cmd_case(args) -> int:
    ok = run_one(args, Path(args.dem), args.name or Path(args.dem).stem)
    print("ALL OK" if ok else "FAILURES")
    return 0 if ok else 1


# Projected TauDEM-Test-Data DEMs with a threshold giving a few dozen links.
TESTDATA = {
    "logan": ("Input/Base/logan.tif", 0.05),
}


def cmd_testdata(args) -> int:
    ok = True
    data = Path(args.data)
    for name, (relative, sqmi) in TESTDATA.items():
        for edge in (True, False):
            for aoi in (False, True):
                case_args = argparse.Namespace(**vars(args))
                case_args.stream_area_sqmi = args.stream_area_sqmi or sqmi
                case_args.no_edge_check = not edge
                case_args.aoi = aoi
                label = f"{name}_{'checked' if edge else 'nc'}{'_aoi' if aoi else ''}"
                ok &= run_one(case_args, data / relative, label)
    print("ALL OK" if ok else "FAILURES")
    return 0 if ok else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rs", required=True, help="taudem-fast executable")
    parser.add_argument("--fim-delineate", required=True, help="fim-commander methods/rog/delineate.py")
    parser.add_argument("--work", required=True, help="scratch directory")
    parser.add_argument("--legacy", choices=("cpp", "rs"), default="cpp")
    parser.add_argument("--cpp-dir", default=os.environ.get("TAUDEM_CPP_DIR", r"C:\Program Files\TauDEM\TauDEM5Exe"))
    parser.add_argument("--ranks", type=int, default=8)
    parser.add_argument("--flow-direction-method", choices=("d8", "dinfinity"), default="d8")
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument("--stages", action="store_true", help="print delineate's stage table")
    parser.add_argument("--rs-arg", action="append", help="extra delineate argument (repeatable)")
    sub = parser.add_subparsers(dest="command", required=True)
    c = sub.add_parser("case")
    c.add_argument("--dem", required=True)
    c.add_argument("--name")
    c.add_argument("--stream-area-sqmi", type=float, required=True)
    c.add_argument("--no-edge-check", action="store_true")
    c.add_argument("--aoi", action="store_true", help="parent and subject areas of interest")
    t = sub.add_parser("testdata")
    t.add_argument("data", help="TauDEM-Test-Data checkout")
    t.add_argument("--stream-area-sqmi", type=float)
    args = parser.parse_args()
    return cmd_case(args) if args.command == "case" else cmd_testdata(args)


if __name__ == "__main__":
    sys.exit(main())
