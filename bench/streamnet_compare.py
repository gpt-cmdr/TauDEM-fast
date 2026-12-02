"""Exact comparisons for TauDEM's StreamNet text and vector products."""
from pathlib import Path
from struct import unpack


def _schema(path: Path) -> list[bytes]:
    with path.with_suffix(".dbf").open("rb") as dbf:
        header = dbf.read(32)
        (size,) = unpack("<H", header[8:10])
        fields = dbf.read(size - 33)
    return [fields[i:i + 12] + fields[i + 16:i + 18] for i in range(0, len(fields), 32)]


def compare_streamnet_output(candidate: Path, reference: Path) -> dict | None:
    suffix = candidate.suffix.lower()
    if suffix == ".dat":
        with candidate.open("rb") as left, reference.open("rb") as right:
            while a := left.read(1024 * 1024):
                if a != right.read(len(a)):
                    break
            else:
                if not right.read(1):
                    return {"status": "EXACT", "detail": "byte-identical text"}
        return {"status": "FAIL", "detail": "text bytes differ"}
    if suffix != ".shp":
        return None

    import geopandas as gpd
    import shapely

    a, b = gpd.read_file(candidate), gpd.read_file(reference)
    if a.crs != b.crs:
        return {"status": "FAIL", "detail": f"shapefile CRS differs ({a.crs} vs {b.crs})"}
    if _schema(candidate) != _schema(reference):
        return {"status": "FAIL", "detail": "DBF field definitions differ"}
    if not a.drop(columns="geometry").equals(b.drop(columns="geometry")):
        return {"status": "FAIL", "detail": "DBF attributes or feature order differ"}
    if not shapely.equals_exact(a.geometry.array, b.geometry.array, tolerance=0).all():
        return {"status": "FAIL", "detail": "shapefile geometries or vertex order differ"}
    return {"status": "EXACT", "detail": f"{len(a)} features with identical geometry, attributes, schema and CRS"}
