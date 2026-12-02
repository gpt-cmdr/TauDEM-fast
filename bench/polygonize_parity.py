#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Parity harness for `taudem-fast polygonize` / `edge-qa` (WP-D3).

Runs fim-commander's legacy Python path (``read_taudem_outputs``,
``delineation_edge_qa`` and ``write_delineation_artifacts`` from
``fim_commander/methods/rog/delineate.py``) and ``taudem-fast polygonize`` on the
same TauDEM outputs and applies the canonical gate of
docs/rust-port/SCOPE-DELINEATE.md section 2.2:

* identical sorted ``terrain_stream_id``;
* per ID ``shapely.normalize(a).equals_exact(shapely.normalize(b), 0.0)``;
* valid Rust geometries;
* identical attributes and edge flags, ``area_sqmi`` within rtol 1e-12;
* identical column order, dtypes and CRS (``gdf.crs == raster crs``);
* streams and outlets: identical rows, order, dtypes and exact geometry;
* ``qa.json``: byte-identical.

Use the venv pinned to fim-commander's ``containers/taudem-stage/requirements.lock``
(geopandas 1.2.0, pandas 2.3.3, pyarrow 25.0.1, rasterio 1.5.2, shapely 2.1.2).

    python polygonize_parity.py synthetic --rs taudem-fast --fim-delineate delineate.py --work DIR
    python polygonize_parity.py case DIR --rs ... --fim-delineate ... [--parent P] [--subject S] [--time]

A case directory holds fim-commander's canonical names: filled_dem.tif, d8.tif,
d8_area_cells.tif, d8_area_checked.tif, original_strahler_order.tif,
catchment_labels.tif and streams.shp.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import math
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import geopandas as gpd
import numpy as np
import pandas as pd
import pyarrow.parquet as pq
import rasterio
import shapely
from rasterio.transform import from_origin
from shapely.geometry import LineString, MultiPolygon, Polygon, box

MISSINGLONG = -2147483647
CANONICAL = (
    "filled_dem.tif",
    "d8.tif",
    "d8_area_cells.tif",
    "d8_area_checked.tif",
    "original_strahler_order.tif",
    "catchment_labels.tif",
)


def load_delineate(path: str):
    spec = importlib.util.spec_from_file_location("fim_delineate", path)
    module = importlib.util.module_from_spec(spec)
    sys.modules["fim_delineate"] = module
    spec.loader.exec_module(module)
    return module


# --------------------------------------------------------------------------
# Running both implementations
# --------------------------------------------------------------------------


def run_legacy(delineate, case: Path, out: Path, parent=None, subject=None) -> dict:
    """The legacy path; returns its phase timings in seconds."""
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    timings = {}
    start = time.perf_counter()
    outputs = delineate.read_taudem_outputs(case)
    timings["read_taudem_outputs"] = time.perf_counter() - start
    start = time.perf_counter()
    outputs.streams.to_parquet(out / "streams.geoparquet", index=False)
    outputs.catchments.to_parquet(out / "subcatchments.geoparquet", index=False)
    outputs.outlets.to_parquet(out / "outlets.geoparquet", index=False)
    timings["to_parquet"] = time.perf_counter() - start
    start = time.perf_counter()
    delineate.delineation_edge_qa(outputs, parent_domain=parent, subject_area=subject)
    timings["delineation_edge_qa"] = time.perf_counter() - start
    # The real writer, for qa.json (it also writes four COGs, not timed here).
    artifacts = out / "artifacts"
    delineate.write_delineation_artifacts(outputs, artifacts, parent_domain=parent, subject_area=subject)
    shutil.copy(artifacts / "qa.json", out / "qa.json")
    shutil.rmtree(artifacts)
    timings["total"] = timings["read_taudem_outputs"] + timings["to_parquet"] + timings["delineation_edge_qa"]
    return timings


def run_rust(rs: str, case: Path, out: Path, parent: Path | None = None, subject: Path | None = None, band_rows=None) -> float:
    if out.exists():
        shutil.rmtree(out)
    argv = [
        rs, "polygonize",
        "-w", str(case / "catchment_labels.tif"),
        "-fel", str(case / "filled_dem.tif"),
        "-checked", str(case / "d8_area_checked.tif"),
        "-net", str(case / "streams.shp"),
        "-o", str(out),
    ]
    if parent is not None:
        argv += ["--parent-domain", str(parent)]
    if subject is not None:
        argv += ["--subject-area", str(subject)]
    if band_rows is not None:
        argv += ["--band-rows", str(band_rows)]
    start = time.perf_counter()
    result = subprocess.run(argv, capture_output=True, text=True)
    elapsed = time.perf_counter() - start
    if result.returncode != 0:
        raise RuntimeError(f"taudem-fast failed: {result.stderr.strip()}")
    return elapsed


# --------------------------------------------------------------------------
# Comparison
# --------------------------------------------------------------------------


NOTES: set[str] = set()


def crs_diff(a, b, path="") -> str:
    """The JSON paths where two PROJJSON values differ."""
    if isinstance(a, dict) and isinstance(b, dict):
        return ", ".join(filter(None, (crs_diff(a.get(k), b.get(k), f"{path}/{k}") for k in sorted(set(a) | set(b)))))
    if isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        return ", ".join(filter(None, (crs_diff(x, y, f"{path}[{i}]") for i, (x, y) in enumerate(zip(a, b)))))
    return "" if a == b else path or "/"


def compare_frames(name: str, legacy_path: Path, rust_path: Path, raster_crs, problems: list[str], *, by_id: bool):
    legacy = gpd.read_parquet(legacy_path)
    rust = gpd.read_parquet(rust_path)
    if list(legacy.columns) != list(rust.columns):
        problems.append(f"{name}: columns {list(rust.columns)} != {list(legacy.columns)}")
        return
    if not legacy.dtypes.equals(rust.dtypes):
        problems.append(f"{name}: dtypes {dict(rust.dtypes)} != {dict(legacy.dtypes)}")
    if rust.crs != raster_crs:
        problems.append(f"{name}: CRS differs from the raster's")
    if legacy.crs != rust.crs:
        problems.append(f"{name}: CRS differs from legacy")
    # Arrow schema (types and nullability) as read back.
    ls, rs_ = pq.read_schema(legacy_path), pq.read_schema(rust_path)
    for lf, rf in zip(ls, rs_):
        if lf.type != rf.type or lf.nullable != rf.nullable:
            problems.append(f"{name}: arrow field {lf.name} {rf.type}/{rf.nullable} != {lf.type}/{lf.nullable}")
    if len(legacy) != len(rust):
        problems.append(f"{name}: {len(rust)} rows != {len(legacy)}")
        return
    if by_id:
        ids_l = legacy.terrain_stream_id.to_numpy()
        ids_r = rust.terrain_stream_id.to_numpy()
        if not np.array_equal(np.sort(ids_l), np.sort(ids_r)) or not np.array_equal(ids_l, ids_r):
            problems.append(f"{name}: terrain_stream_id order/set differs")
            return
    attrs = [c for c in legacy.columns if c not in ("geometry", "area_sqmi")]
    try:
        pd.testing.assert_frame_equal(
            pd.DataFrame(legacy[attrs]), pd.DataFrame(rust[attrs]), check_exact=True
        )
    except AssertionError as error:
        problems.append(f"{name}: attributes differ: {str(error)[:400]}")
    if "area_sqmi" in legacy.columns:
        a, b = legacy.area_sqmi.to_numpy(), rust.area_sqmi.to_numpy()
        if not np.allclose(b, a, rtol=1e-12, atol=0.0):
            worst = np.max(np.abs(b - a) / np.abs(a))
            problems.append(f"{name}: area_sqmi rtol {worst:.3g} > 1e-12")
    lg, rg = legacy.geometry.to_numpy(), rust.geometry.to_numpy()
    # Catchments must be valid; streams and outlets keep TauDEM's geometry,
    # so they need only be as valid as legacy's.
    valid = shapely.is_valid(rg) | (~shapely.is_valid(lg) if not by_id else False)
    if not valid.all():
        problems.append(f"{name}: {int((~valid).sum())} invalid Rust geometries")
    same = np.array([shapely.normalize(x).equals_exact(shapely.normalize(y), 0.0) for x, y in zip(lg, rg)])
    if not same.all():
        bad = np.flatnonzero(~same)[:5]
        ids = rust.iloc[bad]["terrain_stream_id"].tolist() if "terrain_stream_id" in rust else bad.tolist()
        problems.append(f"{name}: {int((~same).sum())} geometries differ (ids {ids})")
    types_l = json.loads(pq.read_schema(legacy_path).metadata[b"geo"])["columns"]["geometry"]
    types_r = json.loads(pq.read_schema(rust_path).metadata[b"geo"])["columns"]["geometry"]
    if types_l.get("geometry_types") != types_r.get("geometry_types"):
        problems.append(f"{name}: geometry_types {types_r.get('geometry_types')} != {types_l.get('geometry_types')}")
    if types_l.get("crs") != types_r.get("crs"):
        # The gate is CRS equality (checked above); text differences are reported.
        NOTES.add(f"{name}: GeoParquet PROJJSON text differs from GeoPandas' ({crs_diff(types_l.get('crs'), types_r.get('crs'))})")
    if types_l.get("bbox") != types_r.get("bbox"):
        problems.append(f"{name}: bbox {types_r.get('bbox')} != {types_l.get('bbox')}")


def compare(case: Path, legacy: Path, rust: Path) -> list[str]:
    problems: list[str] = []
    with rasterio.open(case / "filled_dem.tif") as source:
        raster_crs = gpd.GeoSeries([], crs=source.crs).crs
    compare_frames("subcatchments", legacy / "subcatchments.geoparquet", rust / "subcatchments.geoparquet", raster_crs, problems, by_id=True)
    compare_frames("streams", legacy / "streams.geoparquet", rust / "streams.geoparquet", raster_crs, problems, by_id=False)
    compare_frames("outlets", legacy / "outlets.geoparquet", rust / "outlets.geoparquet", raster_crs, problems, by_id=False)
    # Python's text-mode write_text gives CRLF on Windows; the Linux stage writes LF.
    lq = (legacy / "qa.json").read_bytes().replace(b"\r\n", b"\n")
    rq = (rust / "qa.json").read_bytes()
    if lq != rq:
        problems.append(f"qa.json differs:\n--- legacy\n{lq.decode()}\n--- rust\n{rq.decode()}")
    return problems


def compare_rust_runs(a: Path, b: Path) -> list[str]:
    """Band-size invariance: identical files apart from nothing."""
    problems = []
    for name in ("subcatchments.geoparquet", "streams.geoparquet", "outlets.geoparquet"):
        ta, tb = pq.read_table(a / name), pq.read_table(b / name)
        if not ta.equals(tb):
            problems.append(f"{name} depends on the band size")
    if (a / "qa.json").read_bytes() != (b / "qa.json").read_bytes():
        problems.append("qa.json depends on the band size")
    return problems


# --------------------------------------------------------------------------
# Synthetic cases
# --------------------------------------------------------------------------


def write_case(
    directory: Path,
    labels: np.ndarray,
    *,
    dem_nodata: np.ndarray | None = None,
    edge: np.ndarray | None = None,
    crs: str = "EPSG:32615",
    origin=(500000.0, 4100000.0),
    cell: float = 10.0,
    label_dtype: str = "int32",
    extra_links: int = 0,
    drop_link: int | None = None,
):
    """TauDEM outputs in fim-commander's canonical names around a label grid."""
    if directory.exists():
        shutil.rmtree(directory)
    directory.mkdir(parents=True)
    rows, cols = labels.shape
    transform = from_origin(origin[0], origin[1], cell, cell)
    dem = np.linspace(100.0, 50.0, rows * cols, dtype="float32").reshape(rows, cols)
    fel_nodata = -3.0e38
    if dem_nodata is not None:
        dem[dem_nodata] = fel_nodata
    checked = np.full((rows, cols), 4.0, dtype="float32")
    if edge is not None:
        checked[edge] = -1.0
    lab_nodata = MISSINGLONG if label_dtype == "int32" else -9999.0
    stored = labels.astype(label_dtype)
    stored[labels == MISSINGLONG] = lab_nodata

    def put(name, values, dtype, nodata):
        with rasterio.open(
            directory / name, "w", driver="GTiff", count=1, height=rows, width=cols,
            dtype=dtype, crs=crs, transform=transform, nodata=nodata,
        ) as sink:
            sink.write(values.astype(dtype), 1)

    put("filled_dem.tif", dem, "float32", fel_nodata)
    put("d8.tif", np.full((rows, cols), 1, dtype="int16"), "int16", -32768)
    put("d8_area_cells.tif", checked, "float32", -1.0)
    put("d8_area_checked.tif", checked, "float32", -1.0)
    put("original_strahler_order.tif", np.full((rows, cols), 1, dtype="int16"), "int16", -32768)
    put("catchment_labels.tif", stored, label_dtype, lab_nodata)
    ids = sorted(int(v) for v in np.unique(labels) if v >= 0)
    ids = ids + [max(ids, default=0) + 1 + k for k in range(extra_links)]
    if drop_link is not None:
        ids.remove(drop_link)
    rng = np.random.default_rng(len(ids) + rows * 31 + cols)
    x0, y0 = origin
    geoms = []
    for _ in ids:
        a = (x0 + rng.uniform(0, cols * cell), y0 - rng.uniform(0, rows * cell))
        b = (x0 + rng.uniform(0, cols * cell), y0 - rng.uniform(0, rows * cell))
        geoms.append(LineString([a, b, ((a[0] + b[0]) / 2, a[1])]))
    downstream = [ids[i + 1] if i + 1 < len(ids) else -1 for i in range(len(ids))]
    frame = gpd.GeoDataFrame(
        {
            "LINKNO": np.array(ids, dtype="int32"),
            "DSLINKNO": np.array(downstream, dtype="int32"),
            "strmOrder": np.array([1 + (i % 4) for i in range(len(ids))], dtype="int32"),
            "Length": rng.uniform(0, 1000, len(ids)).round(1),
            "Magnitude": np.arange(len(ids), dtype="int32"),
        },
        geometry=geoms,
        crs=crs,
    )
    frame.to_file(directory / "streams.shp")


def synthetic_cases() -> dict[str, dict]:
    M = MISSINGLONG
    cases: dict[str, dict] = {}

    def grid(text: str) -> np.ndarray:
        rows = [[int(v) if v not in (".", "x") else (-1 if v == "." else M) for v in line.split()] for line in text.strip().splitlines()]
        return np.array(rows, dtype=np.int64)

    cases["pinch_hole_touches_exterior"] = dict(labels=grid("""
        1 1 1 2
        1 0 1 2
        1 1 2 2
        2 2 2 2"""))
    cases["two_holes_touch_diagonally"] = dict(labels=grid("""
        1 1 1 1 1
        1 0 1 1 1
        1 1 0 1 1
        1 1 1 1 1"""))
    cases["checkerboard"] = dict(labels=grid("""
        1 2 1 2 1
        2 1 2 1 2
        1 2 1 2 1
        2 1 2 1 2"""))
    cases["bullseye"] = dict(labels=grid("""
        1 1 1 1 1 1 1
        1 2 2 2 2 2 1
        1 2 1 1 1 2 1
        1 2 1 3 1 2 1
        1 2 1 1 1 2 1
        1 2 2 2 2 2 1
        1 1 1 1 1 1 1"""))
    cases["island_in_hole_touches_corner"] = dict(labels=grid("""
        1 1 1 1 1
        1 1 2 2 1
        1 2 1 2 1
        1 2 2 2 1
        1 1 1 1 1"""))
    cases["hole_chain_to_exterior"] = dict(labels=grid("""
        1 1 1 1 1 1
        1 0 1 1 1 1
        1 1 0 1 1 1
        1 1 1 0 1 1
        1 1 1 1 1 .
        1 1 1 1 . ."""))
    cases["multipart_and_label_zero"] = dict(labels=grid("""
        0 0 . 5 5
        0 . . . 5
        . . 0 . .
        7 . . . 0
        7 7 . 0 0"""))
    cases["nodata_and_missing_labels"] = dict(
        labels=grid("""
        3 3 3 3
        3 x 3 3
        3 3 -5 3
        4 4 4 x"""),
        dem_nodata=np.array([[0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 1, 0, 0]], dtype=bool),
        edge=np.array([[1, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 1]], dtype=bool),
    )
    cases["full_grid_one_label"] = dict(labels=np.full((3, 5), 9, dtype=np.int64))
    cases["single_cell"] = dict(labels=np.array([[4]], dtype=np.int64))
    cases["float_labels_us_feet"] = dict(
        labels=grid("""
        1 1 2
        1 2 2
        2 2 1"""),
        label_dtype="float32",
        crs="EPSG:2278",
        origin=(3001234.567, 13801234.25),
        cell=3.0,
    )
    cases["fractional_origin"] = dict(
        labels=grid("""
        1 1 1 2 2
        1 0 1 2 2
        1 1 2 2 2"""),
        origin=(432404.01909127034, 4662392.446916306),
        cell=30.0,
        extra_links=2,
    )
    rng = np.random.default_rng(20261201)
    for k in range(40):
        rows, cols = rng.integers(1, 40, size=2)
        nlab = int(rng.integers(1, 6))
        labels = rng.integers(0, nlab, size=(rows, cols)).astype(np.int64)
        bg = rng.random((rows, cols)) < rng.uniform(0, 0.4)
        labels[bg] = -1
        missing = rng.random((rows, cols)) < 0.05
        labels[missing] = M
        dem_nodata = rng.random((rows, cols)) < 0.05
        edge = rng.random((rows, cols)) < 0.05
        cases[f"random_{k:02d}"] = dict(
            labels=labels, dem_nodata=dem_nodata, edge=edge,
            origin=(500000.0 + rng.uniform(0, 1000), 4100000.0 + rng.uniform(0, 1000)),
            cell=float(rng.choice([1.0, 3.0, 10.0, 0.3, 2.5])),
        )
    for k in range(6):
        rows, cols = rng.integers(150, 400, size=2)
        nlab = int(rng.integers(20, 200))
        # Blocky regions with speckle: many pinches, holes and multipart labels.
        coarse = rng.integers(0, nlab, size=(rows // 4 + 1, cols // 4 + 1))
        labels = np.kron(coarse, np.ones((4, 4), dtype=np.int64))[:rows, :cols].astype(np.int64)
        speckle = rng.random((rows, cols)) < 0.15
        labels[speckle] = rng.integers(0, nlab, size=int(speckle.sum()))
        labels[rng.random((rows, cols)) < 0.03] = -1
        cases[f"stress_{k}"] = dict(
            labels=labels, dem_nodata=rng.random((rows, cols)) < 0.01, edge=rng.random((rows, cols)) < 0.02,
            origin=(600000.123 + rng.uniform(0, 100), 3300000.456 + rng.uniform(0, 100)), cell=3.0,
        )
    # Inputs both implementations must refuse.
    cases["refuse_geographic"] = dict(labels=grid("1 2"), crs="EPSG:4326", origin=(-97.0, 30.0), cell=0.001)
    cases["refuse_label_without_stream"] = dict(labels=grid("1 2"), drop_link=2)
    cases["refuse_no_catchments"] = dict(labels=grid(". ."), extra_links=1)
    return cases


def stage_testdata(data: Path, work: Path) -> dict[str, Path]:
    """TauDEM-Test-Data StreamNet reference outputs under fim-commander's names."""
    sets = {
        "testdata_logan": ("Base", "loganfel", "loganp", "loganad8", "loganord3", "loganw", "logannet"),
        "testdata_logan_sw": ("Base", "loganfel", "loganp", "loganad8", "loganord5", "loganw1", "logannet1"),
        "testdata_enogeo": ("Geographic", "enogeofel", "enogeop", "enogeoad8", "enogeoord3", "enogeow", "enogeonet"),
    }
    staged = {}
    for name, (folder, fel, p, ad8, ord_, w, net) in sets.items():
        src = data / "ReferenceResult" / folder
        if not (src / f"{w}.tif").exists():
            continue
        dst = work / "cases" / name
        if dst.exists():
            shutil.rmtree(dst)
        dst.mkdir(parents=True)
        for source, target in ((fel, "filled_dem"), (p, "d8"), (ad8, "d8_area_cells"), (ad8, "d8_area_checked"),
                               (ord_, "original_strahler_order"), (w, "catchment_labels")):
            shutil.copy(src / f"{source}.tif", dst / f"{target}.tif")
        for ext in ("shp", "shx", "dbf", "prj"):
            shutil.copy(src / f"{net}.{ext}", dst / f"streams.{ext}")
        staged[name] = dst
    return staged


def aoi_frames(case: Path, crs) -> tuple[gpd.GeoDataFrame, gpd.GeoDataFrame]:
    """Slanted, holed and multipart polygons inside the grid."""
    with rasterio.open(case / "filled_dem.tif") as source:
        b = source.bounds
    w, h = b.right - b.left, b.top - b.bottom

    def p(fx, fy):
        return (b.left + fx * w, b.bottom + fy * h)

    outer = Polygon([p(0.05, 0.1), p(0.93, 0.03), p(0.81, 0.97), p(0.12, 0.88)], [[p(0.4, 0.4), p(0.6, 0.42), p(0.5, 0.61)]])
    parent = gpd.GeoDataFrame(geometry=[outer], crs=crs)
    subject = gpd.GeoDataFrame(
        geometry=[MultiPolygon([Polygon([p(0.0, 0.0), p(0.3, 0.0), p(0.0, 0.3)]), box(*p(0.6, 0.6), *p(1.0, 1.0))])],
        crs=crs,
    )
    return parent, subject


# --------------------------------------------------------------------------
# Commands
# --------------------------------------------------------------------------


def run_case(args, case: Path, name: str, *, with_aoi: bool, band_sizes=(1, 2, 3, 7)) -> bool:
    delineate = load_delineate(args.fim_delineate)
    work = Path(args.work) / name
    ok = True
    variants = [("whole_grid", None, None)]
    if with_aoi:
        with rasterio.open(case / "filled_dem.tif") as source:
            crs = source.crs
        parent, subject = aoi_frames(case, crs)
        aoi = work / "aoi"
        aoi.mkdir(parents=True, exist_ok=True)
        parent.to_parquet(aoi / "parent.geoparquet")
        subject.to_file(aoi / "subject.geojson", driver="GeoJSON")
        variants += [("parent", parent, None), ("parent_subject", parent, subject)]
    for label, parent, subject in variants:
        legacy = work / f"legacy_{label}"
        rust = work / f"rust_{label}"
        try:
            lt = run_legacy(delineate, case, legacy, parent, subject)
        except ValueError as error:
            # Both must refuse the same inputs.
            try:
                run_rust(args.rs, case, rust)
                print(f"FAIL {name}/{label}: legacy refused ({error}) but Rust accepted")
                ok = False
            except RuntimeError as rust_error:
                same = str(error).split(":")[0] in str(rust_error)
                print(f"{'ok  ' if same else 'FAIL'} {name}/{label}: both refuse ({error} | {rust_error})")
                ok &= same
            continue
        p = work / "aoi" / "parent.geoparquet" if parent is not None else None
        s = work / "aoi" / "subject.geojson" if subject is not None else None
        rt = run_rust(args.rs, case, rust, p, s)
        problems = compare(case, legacy, rust)
        if label == "whole_grid":
            for rows in band_sizes:
                banded = work / f"rust_band{rows}"
                run_rust(args.rs, case, banded, band_rows=rows)
                problems += [f"band {rows}: {x}" for x in compare_rust_runs(rust, banded)]
        status = "ok  " if not problems else "FAIL"
        count = len(gpd.read_parquet(rust / "subcatchments.geoparquet")) if (rust / "subcatchments.geoparquet").exists() else 0
        print(f"{status} {name}/{label}: {count} catchments; legacy {lt['total']:.3f} s, rust {rt:.3f} s")
        for problem in problems:
            print(f"     {problem}")
        for note in sorted(NOTES):
            print(f"     note: {note}")
        NOTES.clear()
        ok &= not problems
    return ok


def cmd_synthetic(args) -> int:
    root = Path(args.work) / "cases"
    ok = True
    for name, spec in synthetic_cases().items():
        case = root / name
        write_case(case, **spec)
        ok &= run_case(args, case, name, with_aoi=True)
    print("ALL OK" if ok else "FAILURES")
    return 0 if ok else 1


def cmd_testdata(args) -> int:
    ok = True
    for name, case in stage_testdata(Path(args.data), Path(args.work)).items():
        ok &= run_case(args, case, name, with_aoi=True, band_sizes=(1, 7, 64))
    print("ALL OK" if ok else "FAILURES")
    return 0 if ok else 1


def cmd_case(args) -> int:
    case = Path(args.case)
    name = args.name or case.name
    ok = run_case(args, case, name, with_aoi=args.aoi, band_sizes=args.band_rows)
    if args.time:
        delineate = load_delineate(args.fim_delineate)
        legacy_runs = [run_legacy(delineate, case, Path(args.work) / name / "time_legacy") for _ in range(args.repeat)]
        rust_runs = [run_rust(args.rs, case, Path(args.work) / name / "time_rust") for _ in range(args.repeat)]
        best = min(legacy_runs, key=lambda t: t["total"])
        print(
            f"time {name}: legacy best {best['total']:.3f} s "
            f"(read_taudem_outputs {best['read_taudem_outputs']:.3f}, to_parquet {best['to_parquet']:.3f}, "
            f"edge_qa {best['delineation_edge_qa']:.3f}); rust best {min(rust_runs):.3f} s "
            f"(all {', '.join(f'{t:.3f}' for t in rust_runs)})"
        )
    print("ALL OK" if ok else "FAILURES")
    return 0 if ok else 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rs", required=True, help="taudem-fast executable")
    parser.add_argument("--fim-delineate", required=True, help="fim-commander methods/rog/delineate.py")
    parser.add_argument("--work", required=True, help="scratch directory")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("synthetic")
    t = sub.add_parser("testdata")
    t.add_argument("data", help="TauDEM-Test-Data checkout")
    c = sub.add_parser("case")
    c.add_argument("case")
    c.add_argument("--name")
    c.add_argument("--aoi", action="store_true", help="also check parent/subject area-of-interest QA")
    c.add_argument("--band-rows", type=int, nargs="*", default=[64, 1000])
    c.add_argument("--time", action="store_true")
    c.add_argument("--repeat", type=int, default=3)
    args = parser.parse_args()
    return {"synthetic": cmd_synthetic, "testdata": cmd_testdata, "case": cmd_case}[args.command](args)


if __name__ == "__main__":
    sys.exit(main())
