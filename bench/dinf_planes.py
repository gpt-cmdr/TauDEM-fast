#!/usr/bin/env python3
"""Measure how well D-infinity contributing area is conserved.

Planes: one straight path of L cells (1 m cells, edge checking off) towards
each of the eight neighbors. The area at the end of the path should be L.
Cardinal paths, and diagonals up to --max-square cells, run dinfflowdir and
areadinf on the plane. Longer diagonals would need an L x L grid, so areadinf
runs on one square segment at a time with the constant diagonal angle, and the
area at the end of a segment becomes the weight of the next segment's first
cell.

--dem: on a real projected DEM, compare areadinf with a Float64 accumulation of
the same angles in which each cell's shares are rescaled to sum to one.

With --cpp both engines run the planes and every output grid is compared bit
for bit. With --dem, only areadinf is compared, on taudem-fast's angles: C++
binaries older than upstream's double-precision slope change give slightly
different angles on real terrain (bench/results/wp-d6-dinfinity.md).

    python bench/dinf_planes.py --fast rust/target/release/taudem-fast \
        --cpp "C:/Program Files/TauDEM/TauDEM5Exe" --lengths 10000 100000
"""

import argparse
import collections
import math
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np
import rasterio
from rasterio.transform import from_origin

from taudem_bench_common import cpp_executable

# East first, then counterclockwise, as in TauDEM. (column step, row step)
DIRECTIONS = {"E": (1, 0), "NE": (1, -1), "N": (0, -1), "NW": (-1, -1),
              "W": (-1, 0), "SW": (-1, 1), "S": (0, 1), "SE": (1, 1)}
PI = 3.14159265359  # TauDEM's constant
ANGLE_NODATA = -3.4028234663852886e38
CPP_NAMES = {"pitremove": "PitRemove", "dinfflowdir": "DinfFlowDir",
             "areadinf": "AreaDinf"}


def write(path, array, nodata):
    height, width = array.shape
    with rasterio.open(path, "w", driver="GTiff", width=width, height=height,
                       count=1, dtype="float32", crs="EPSG:26912",
                       transform=from_origin(400000, 4600000, 1, 1),
                       nodata=nodata, compress="deflate") as dataset:
        dataset.write(array, 1)


def read(path):
    with rasterio.open(path) as dataset:
        return dataset.read(1)


class Engines:
    def __init__(self, fast, cpp, work):
        self.fast, self.cpp, self.work = fast, cpp, work

    def run(self, tool, inputs, outputs, extra=(), compare=True):
        """Run one tool in each engine. Returns the taudem-fast output paths."""
        paths = {}
        compare = compare and bool(self.cpp)
        for engine in ["fast"] + (["cpp"] if compare else []):
            if engine == "fast":
                command = [self.fast, tool]
            else:
                command = [cpp_executable(Path(self.cpp), CPP_NAMES[tool])]
            for flag, name in inputs.items():
                command += [flag, str(self.work / name)]
            paths[engine] = {f: self.work / f"{engine}_{f[1:]}.tif" for f in outputs}
            for flag, path in paths[engine].items():
                command += [flag, str(path)]
            command += list(extra)
            if engine == "fast":
                command += ["--mode", "in-memory"]
            done = subprocess.run(command, capture_output=True, text=True)
            if done.returncode:
                sys.exit(f"{command} exited with {done.returncode}\n{done.stdout}{done.stderr}")
        if compare:
            for flag in outputs:
                ours, theirs = read(paths["fast"][flag]), read(paths["cpp"][flag])
                if not np.array_equal(ours.view(np.uint32), theirs.view(np.uint32)):
                    sys.exit(f"{tool} {flag}: C++ and taudem-fast differ")
        return paths["fast"]


def plane_end_area(engines, name, length):
    dx, dy = DIRECTIONS[name]
    width = length + 2 if dx else 3
    height = length + 2 if dy else 3
    x = np.arange(width, dtype=np.float32)[None, :]
    y = np.arange(height, dtype=np.float32)[:, None]
    z = np.float32(4e6) - (np.float32(dx) * x + np.float32(dy) * y)
    write(engines.work / "dem.tif", np.broadcast_to(z, (height, width)), -9999.0)
    flow = engines.run("dinfflowdir", {"-fel": "dem.tif"}, ["-ang", "-slp"])
    shutil.copyfile(flow["-ang"], engines.work / "angles.tif")
    area = engines.run("areadinf", {"-ang": "angles.tif"}, ["-sca"], ["-nc"])
    row = length if dy > 0 else 1
    column = length if dx > 0 else 1
    return float(read(area["-sca"])[row, column])


def chained_end_area(engines, name, length, max_square):
    dx, dy = DIRECTIONS[name]
    ray = list(DIRECTIONS).index(name) * math.pi / 4
    value = np.float32(1)
    for offset in range(0, length - 1, max_square - 1):
        segment = min(max_square, length - offset)
        size = segment + 2
        angles = np.full((size, size), ANGLE_NODATA, np.float32)
        angles[1:-1, 1:-1] = np.float32(ray)
        write(engines.work / "angles.tif", angles, ANGLE_NODATA)
        head = (1 if dy > 0 else segment), (1 if dx > 0 else segment)
        end = (segment if dy > 0 else 1), (segment if dx > 0 else 1)
        weights = np.ones((size, size), np.float32)
        weights[head] = value
        write(engines.work / "weights.tif", weights, -9999.0)
        area = engines.run("areadinf", {"-ang": "angles.tif", "-wg": "weights.tif"},
                           ["-sca"], ["-nc"])
        value = read(area["-sca"])[end]
    return float(value)


def real_dem(engines, source):
    shutil.copyfile(source, engines.work / "dem.tif")
    filled = engines.run("pitremove", {"-z": "dem.tif"}, ["-fel"], compare=False)
    shutil.copyfile(filled["-fel"], engines.work / "filled.tif")
    flow = engines.run("dinfflowdir", {"-fel": "filled.tif"}, ["-ang", "-slp"],
                       compare=False)
    shutil.copyfile(flow["-ang"], engines.work / "angles.tif")
    area_path = engines.run("areadinf", {"-ang": "angles.tif"}, ["-sca"], ["-nc"])
    with rasterio.open(engines.work / "angles.tif") as dataset:
        angles, nodata = dataset.read(1), dataset.nodata
        # Match areadinf's projected spacing, including rotated transforms.
        dx, dy = abs(dataset.transform.a), abs(dataset.transform.e)
        if dataset.crs.is_geographic:
            sys.exit("--dem needs a projected DEM")
    area = read(area_path["-sca"])

    height, width = angles.shape
    diagonal = math.atan2(dy, dx)
    azimuth = [-diagonal, 0.0, diagonal, PI / 2, PI - diagonal, PI,
               PI + diagonal, 1.5 * PI, 2 * PI - diagonal, 2 * PI]
    steps = list(DIRECTIONS.values())
    valid = (np.abs(angles - np.float32(nodata)) >= 1e-5).ravel().tolist()
    flat = angles.ravel().tolist()
    lossy = {float(np.float32(azimuth[list(DIRECTIONS).index(n) + 1]))
             for n in ("N", "W", "SW", "SE")}
    targets = [()] * len(flat)
    waiting = [0] * len(flat)
    small = 0
    for i, angle in enumerate(flat):
        if not valid[i]:
            continue
        shares = []
        for k in range(1, 9):
            a = angle
            if k == 1 and a > PI:
                a = float(np.float32(a - 2 * PI))
            low, center, high = azimuth[k - 1], azimuth[k], azimuth[k + 1]
            if a <= low or a >= high:
                continue
            p = (high - a) / (high - center) if a > center else (a - low) / (center - low)
            if p < 1e-5:
                small += p > 1e-6  # well above a rounding residue
                continue
            row, column = divmod(i, width)
            x, y = column + steps[k - 1][0], row + steps[k - 1][1]
            if 0 <= x < width and 0 <= y < height:
                shares.append((y * width + x, p))
        targets[i] = shares
        for j, _ in shares:
            waiting[j] += 1

    exact = [0.0] * len(flat)
    queue = collections.deque(i for i in range(len(flat)) if valid[i] and not waiting[i])
    while queue:
        i = queue.popleft()
        exact[i] += dx
        total = sum(p for _, p in targets[i])
        for j, p in targets[i]:
            exact[j] += exact[i] * p / total
            waiting[j] -= 1
            if not waiting[j] and valid[j]:
                queue.append(j)

    exact = np.array(exact).reshape(height, width)
    # The largest basin among cells that areadinf gives a value.
    outlet = np.unravel_index(np.argmax(np.where(area > 0, exact, 0)), exact.shape)
    count = sum(valid)
    on_lossy = sum(1 for i, a in enumerate(flat) if valid[i] and a in lossy)
    print(f"{Path(source).name}: {width}x{height}, cell {dx:g} x {dy:g}, {count} cells")
    if engines.cpp:
        print("  areadinf on the same angles: both engines, bit-identical")
    print(f"  cells flowing exactly N, W, SW or SE: {on_lossy} ({100 * on_lossy / count:.2f}%)")
    print(f"  shares between 1e-6 and 1e-5: {small}")
    print(f"  largest basin: areadinf {float(area[outlet]):.1f}, Float64 {exact[outlet]:.1f}, "
          f"difference {100 * (float(area[outlet]) - exact[outlet]) / exact[outlet]:+.4f}%")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fast", required=True, help="taudem-fast executable")
    parser.add_argument("--cpp", help="directory holding the C++ TauDEM executables")
    parser.add_argument("--lengths", type=int, nargs="*", default=[2000, 10000])
    parser.add_argument("--directions", nargs="*", choices=DIRECTIONS, default=list(DIRECTIONS))
    parser.add_argument("--max-square", type=int, default=4000)
    parser.add_argument("--dem", help="projected DEM for the real-terrain comparison")
    args = parser.parse_args()
    if args.max_square < 2 or any(length < 2 for length in args.lengths):
        parser.error("--max-square and each path length must be at least 2")
    fast = str(Path(args.fast).resolve())
    with tempfile.TemporaryDirectory() as folder:
        engines = Engines(fast, args.cpp, Path(folder))
        engines_run = "both engines, bit-identical" if args.cpp else "taudem-fast only"
        for length in args.lengths:
            for name in args.directions:
                chained = all(DIRECTIONS[name]) and length > args.max_square
                if chained:
                    end = chained_end_area(engines, name, length, args.max_square)
                else:
                    end = plane_end_area(engines, name, length)
                print(f"{name:>2} {length:>8} cells: area {end:<12.10g} "
                      f"lost {100 * (length - end) / length:.4f}% "
                      f"({'chained areadinf' if chained else 'plane'}; {engines_run})",
                      flush=True)
        if args.dem:
            real_dem(engines, args.dem)


if __name__ == "__main__":
    main()
