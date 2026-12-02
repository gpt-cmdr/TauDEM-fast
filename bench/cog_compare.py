#!/usr/bin/env python3
"""Compare taudem-fast `pipeline --cog-dir` COGs with the COGs fim-commander writes.

fim-commander's `taudem-delineate` stage (`methods/rog/delineate.py`) reads TauDEM's
GeoTIFFs with rasterio, converts them (`read_taudem_outputs`, `accumulation_sqmi`) and
writes four Float32 COGs with rasterio's COG driver and its defaults
(`write_delineation_artifacts`). taudem-fast writes the same four products itself.

Build the reference COGs from a taudem-fast run's plain GeoTIFFs (bit-identical to C++
TauDEM's), exactly as delineate.py does:

    python cog_compare.py reference --fel fel.tif --p p.tif --area ad8.tif \
        --checked ad8_checked.tif --out ref_dir [--fim-commander <repo>]

`--area` is the primary area delineate.py converts to square miles (checked, or
unchecked when the stage disables the edge check); `--checked` is the checked area
(defaults to `--area`). With `--fim-commander`, `accumulation_sqmi` is imported from
that checkout instead of the copy below.

Compare two directories of the four products (full resolution bit for bit, nodata
masks, every overview level, the layout and the creation profile):

    python cog_compare.py compare ref_dir cog_dir [--json out.json]

For rasters too large to hold in memory, check taudem-fast COGs directly against the
plain GeoTIFFs, strip by strip, without writing reference COGs:

    python cog_compare.py derive --fel fel.tif --p p.tif --area ad8.tif \
        --checked ad8_checked.tif cog_dir

Every COG is validated with rio-cogeo's `cog_validate`, and with GDAL's
`validate_cloud_optimized_geotiff` when `--gdal-python` names a Python with
`osgeo_utils`. Exit status 0 when every full-resolution product is identical and every
file is a valid COG.
"""
from __future__ import annotations

import argparse
import json
import math
import subprocess
import sys
from pathlib import Path

import numpy as np
import rasterio
from rasterio.windows import Window

PRODUCTS = (
    "filled_dem.tif",
    "flow_direction.tif",
    "flow_accumulation_sqmi.tif",
    "edge_contamination.tif",
)
NODATA = -9999.0
SQFT_PER_SQMI = 5280.0**2
STRIP_ROWS = 512


def accumulation_sqmi_copy(values, *, cell_area_sqft: float, method: str = "d8"):
    """delineate.py's `accumulation_sqmi` (D8 branch), verbatim in effect."""
    if not math.isfinite(cell_area_sqft) or cell_area_sqft <= 0:
        raise ValueError("cell_area_sqft must be finite and positive")
    factor = cell_area_sqft if method == "d8" else math.sqrt(cell_area_sqft)
    return values * (factor / SQFT_PER_SQMI)


def load_accumulation_sqmi(repo: str | None):
    if not repo:
        return accumulation_sqmi_copy
    sys.path.insert(0, str(Path(repo) / "src"))
    from fim_commander.methods.rog.delineate import accumulation_sqmi  # noqa: PLC0415

    return accumulation_sqmi


def cell_area_sqft(crs, transform) -> float:
    """delineate.py's `read_taudem_outputs` cell area."""
    if crs is None or not crs.is_projected:
        raise ValueError("CRS_OR_UNITS_UNVERIFIED: projected CRS required")
    _, metres_per_unit = crs.linear_units_factor
    ft_per_unit = metres_per_unit / 0.3048
    if (
        transform.b != 0
        or transform.d != 0
        or not math.isclose(abs(transform.a), abs(transform.e), rel_tol=1e-8)
    ):
        raise ValueError("CRS_OR_UNITS_UNVERIFIED: square north-up grid required")
    return abs(transform.a * transform.e) * ft_per_unit**2


# --------------------------------------------------------------------------- reference


def reference(args) -> int:
    accumulation_sqmi = load_accumulation_sqmi(args.fim_commander)
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    with rasterio.open(args.fel) as source:
        filled = source.read(1, masked=True)
        crs, transform = source.crs, source.transform
        dimensions = source.shape
    area_sqft = cell_area_sqft(crs, transform)

    def raster(path: str):
        with rasterio.open(path) as source:
            if source.crs != crs or source.transform != transform or source.shape != dimensions:
                raise ValueError(f"INPUT_ARTIFACT_INVALID: grid mismatch in {path}")
            return source.read(1, masked=True)

    direction = raster(args.p)
    accumulation = accumulation_sqmi(raster(args.area), cell_area_sqft=area_sqft, method="d8")
    valid = ~np.ma.getmaskarray(filled)
    edge = valid & np.ma.getmaskarray(raster(args.checked or args.area))
    # write_delineation_artifacts, as written in delineate.py.
    for filename, values in (
        ("filled_dem.cog.tif", filled),
        ("flow_direction.tif", direction),
        ("flow_accumulation_sqmi.tif", accumulation),
        ("edge_contamination.tif", np.ma.array(edge.astype("float32"), mask=~valid)),
    ):
        with rasterio.open(
            out / filename,
            "w",
            driver="COG",
            width=values.shape[1],
            height=values.shape[0],
            count=1,
            dtype="float32",
            crs=crs,
            transform=transform,
            nodata=-9999.0,
        ) as sink:
            sink.write(np.ma.array(values).filled(-9999.0).astype("float32"), 1)
    (out / "filled_dem.cog.tif").replace(out / "filled_dem.tif")
    print(f"reference COGs in {out} (cell area {area_sqft!r} sq ft, rasterio "
          f"{rasterio.__version__}, GDAL {rasterio.__gdal_version__}, numpy {np.__version__})")
    return 0


# --------------------------------------------------------------------------- validation


def validate(path: Path, gdal_python: str | None) -> dict:
    from rio_cogeo.cogeo import cog_validate  # noqa: PLC0415

    valid, errors, warnings = cog_validate(str(path), quiet=True)
    result = {"rio_cogeo_valid": bool(valid), "rio_cogeo_errors": errors,
              "rio_cogeo_warnings": warnings}
    if gdal_python:
        run = subprocess.run(
            [gdal_python, "-m", "osgeo_utils.samples.validate_cloud_optimized_geotiff",
             "--full-check=yes", str(path)],
            capture_output=True, text=True, check=False)
        result["gdal_valid"] = run.returncode == 0
        result["gdal_output"] = (run.stdout + run.stderr).strip()
    return result


def profile(path: Path) -> dict:
    with rasterio.open(path) as src:
        structure = src.tags(ns="IMAGE_STRUCTURE")
        with open(path, "rb") as f:
            head = f.read(4)
        return {
            "driver": src.driver,
            "dtype": src.dtypes[0],
            "count": src.count,
            "shape": list(src.shape),
            "nodata": src.nodata,
            "blocks": [list(b) for b in src.block_shapes],
            "compression": str(src.compression.value if src.compression else None),
            "predictor": structure.get("PREDICTOR", "1 (none)"),
            "layout": structure.get("LAYOUT"),
            "interleave": structure.get("INTERLEAVE"),
            "overviews": src.overviews(1),
            "area_or_point": src.tags().get("AREA_OR_POINT"),
            "bigtiff": head[2:4] in (b"\x2b\x00", b"\x00\x2b"),
            "crs": src.crs.to_wkt() if src.crs else None,
            "transform": list(src.transform)[:6],
            "file_bytes": path.stat().st_size,
        }


# --------------------------------------------------------------------------- comparison


def compare_level(a: Path, b: Path, level: int | None) -> dict:
    """Bitwise comparison of one level (None: full resolution), in strips."""
    kwargs = {} if level is None else {"overview_level": level}
    with rasterio.open(a, **kwargs) as ra, rasterio.open(b, **kwargs) as rb:
        if ra.shape != rb.shape:
            return {"status": "SHAPE", "a": list(ra.shape), "b": list(rb.shape)}
        height, width = ra.shape
        cells = differ = mask_mismatch = 0
        max_abs = 0.0
        for row in range(0, height, STRIP_ROWS):
            window = Window(0, row, width, min(STRIP_ROWS, height - row))
            x = ra.read(1, window=window)
            y = rb.read(1, window=window)
            cells += x.size
            xn, yn = x == np.float32(NODATA), y == np.float32(NODATA)
            mask_mismatch += int(np.count_nonzero(xn != yn))
            ne = x.view(np.uint32) != y.view(np.uint32)
            differ += int(np.count_nonzero(ne))
            both = ne & ~xn & ~yn
            if both.any():
                max_abs = max(max_abs, float(np.max(np.abs(x[both].astype(np.float64)
                                                           - y[both].astype(np.float64)))))
        status = "EXACT" if differ == 0 else "DIFF"
        return {"status": status, "cells": cells, "differ": differ,
                "mask_mismatch": mask_mismatch, "max_abs_diff": max_abs}


def compare(args) -> int:
    ref, cog = Path(args.ref), Path(args.cog)
    report, ok = {}, True
    for name in PRODUCTS:
        a, b = ref / name, cog / name
        entry = {"reference": profile(a), "taudem_fast": profile(b),
                 "valid_reference": validate(a, args.gdal_python),
                 "valid_taudem_fast": validate(b, args.gdal_python)}
        entry["profile_differences"] = {
            k: [entry["reference"][k], entry["taudem_fast"][k]]
            for k in entry["reference"]
            if k not in ("file_bytes", "crs") and entry["reference"][k] != entry["taudem_fast"][k]
        }
        with rasterio.open(a) as ra, rasterio.open(b) as rb:
            entry["same_crs"] = ra.crs == rb.crs
        entry["full"] = compare_level(a, b, None)
        levels = min(len(entry["reference"]["overviews"]), len(entry["taudem_fast"]["overviews"]))
        entry["overview_levels"] = [compare_level(a, b, i) for i in range(levels)]
        good = (entry["full"]["status"] == "EXACT" and entry["full"]["mask_mismatch"] == 0
                and entry["valid_taudem_fast"]["rio_cogeo_valid"]
                and entry["valid_taudem_fast"].get("gdal_valid", True) and entry["same_crs"])
        ok &= good
        report[name] = entry
        full = entry["full"]
        print(f"{name}: full resolution {full['status']} ({full.get('differ', '?')} cells differ "
              f"of {full.get('cells', '?')}, nodata mask mismatch {full.get('mask_mismatch', '?')}); "
              f"COG valid: reference {entry['valid_reference']['rio_cogeo_valid']}, "
              f"taudem-fast {entry['valid_taudem_fast']['rio_cogeo_valid']}"
              + (f" (GDAL: {entry['valid_reference'].get('gdal_valid')}, "
                 f"{entry['valid_taudem_fast'].get('gdal_valid')})" if args.gdal_python else ""))
        for i, level in enumerate(entry["overview_levels"]):
            print(f"  overview {i} ({entry['reference']['overviews'][i]}x): {level['status']}, "
                  f"{level.get('differ')} of {level.get('cells')} cells differ, "
                  f"max |d| {level.get('max_abs_diff')}, mask mismatch {level.get('mask_mismatch')}")
        if entry["profile_differences"]:
            print(f"  profile differences (reference, taudem-fast): {entry['profile_differences']}")
        print(f"  bytes: reference {entry['reference']['file_bytes']:,}, "
              f"taudem-fast {entry['taudem_fast']['file_bytes']:,}; same CRS {entry['same_crs']}")
    if args.json:
        Path(args.json).write_text(json.dumps(report, indent=2, default=str))
    return 0 if ok else 1


# --------------------------------------------------------------------------- derive


def derive(args) -> int:
    """Check COGs strip by strip against conversions of the plain GeoTIFFs."""
    accumulation_sqmi = load_accumulation_sqmi(args.fim_commander)
    cog = Path(args.cog)
    sources = {k: rasterio.open(v) for k, v in
               (("fel", args.fel), ("p", args.p), ("area", args.area),
                ("checked", args.checked or args.area))}
    outputs = {name: rasterio.open(cog / name) for name in PRODUCTS}
    fel = sources["fel"]
    area_sqft = cell_area_sqft(fel.crs, fel.transform)
    height, width = fel.shape
    counts = {name: [0, 0] for name in PRODUCTS}  # differing cells, nodata mismatches
    for row in range(0, height, STRIP_ROWS):
        window = Window(0, row, width, min(STRIP_ROWS, height - row))
        filled = sources["fel"].read(1, window=window, masked=True)
        direction = sources["p"].read(1, window=window, masked=True)
        accumulation = accumulation_sqmi(sources["area"].read(1, window=window, masked=True),
                                         cell_area_sqft=area_sqft, method="d8")
        valid = ~np.ma.getmaskarray(filled)
        edge = valid & np.ma.getmaskarray(sources["checked"].read(1, window=window, masked=True))
        expected = {
            "filled_dem.tif": filled,
            "flow_direction.tif": direction,
            "flow_accumulation_sqmi.tif": accumulation,
            "edge_contamination.tif": np.ma.array(edge.astype("float32"), mask=~valid),
        }
        for name, values in expected.items():
            want = np.ma.array(values).filled(-9999.0).astype("float32")
            got = outputs[name].read(1, window=window)
            counts[name][0] += int(np.count_nonzero(want.view(np.uint32) != got.view(np.uint32)))
            counts[name][1] += int(np.count_nonzero((want == NODATA) != (got == NODATA)))
    ok = True
    for name in PRODUCTS:
        v = validate(cog / name, args.gdal_python)
        p = profile(cog / name)
        good = counts[name] == [0, 0] and v["rio_cogeo_valid"] and v.get("gdal_valid", True)
        ok &= good
        print(f"{name}: {'EXACT' if counts[name] == [0, 0] else 'DIFF'} "
              f"({counts[name][0]} cells differ of {height * width}, nodata mask mismatch "
              f"{counts[name][1]}); COG valid {v['rio_cogeo_valid']}"
              + (f", GDAL {v.get('gdal_valid')}" if args.gdal_python else "")
              + f"; blocks {p['blocks']}, {p['compression']}, predictor {p['predictor']}, "
              f"overviews {p['overviews']}, BigTIFF {p['bigtiff']}, {p['file_bytes']:,} bytes")
        if not v["rio_cogeo_valid"] or not v.get("gdal_valid", True):
            print(f"  {v}")
    return 0 if ok else 1


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("reference", "derive"):
        p = sub.add_parser(name)
        p.add_argument("--fel", required=True)
        p.add_argument("--p", required=True)
        p.add_argument("--area", required=True, help="primary area in cells (d8_area_cells)")
        p.add_argument("--checked", help="checked area in cells (default --area)")
        p.add_argument("--fim-commander", help="fim-commander checkout for accumulation_sqmi")
    sub.choices["reference"].add_argument("--out", required=True)
    sub.choices["derive"].add_argument("cog")
    sub.choices["derive"].add_argument("--gdal-python")
    c = sub.add_parser("compare")
    c.add_argument("ref")
    c.add_argument("cog")
    c.add_argument("--json")
    c.add_argument("--gdal-python")
    args = ap.parse_args()
    return {"reference": reference, "compare": compare, "derive": derive}[args.cmd](args)


if __name__ == "__main__":
    sys.exit(main())
