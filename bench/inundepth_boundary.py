#!/usr/bin/env python3
"""Characterize C++ InunDepth when the forecast flow equals a rating-table flow.

Compiles the unmodified src/InunDepth.cpp against small single-process stand-ins
for MPI and TauDEM's raster classes, so it needs a C++17 compiler but no MPI or
GDAL. InunDepth is not ported to Rust. See docs/upstream-behavior.md.

    python bench/inundepth_boundary.py            # uses $CXX or g++

Exits 0 while the source behaves as documented, 1 when it no longer does.
"""

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

SOURCE = Path(__file__).resolve().parent.parent / "src" / "InunDepth.cpp"

STUBS = {
    "mpi.h": r"""
#pragma once
#include <cstring>
typedef int MPI_Datatype;
#define MPI_INT 4
#define MPI_FLOAT 40
#define MPI_DOUBLE 8
#define MPI_SUM 0
#define MPI_BYTES(n, t) ((size_t)(n) * ((t) == MPI_DOUBLE ? 8 : 4))
inline int MPI_Init(void*, void*) { return 0; }
inline int MPI_Finalize() { return 0; }
inline int MPI_Comm_rank(int, int* r) { *r = 0; return 0; }
inline int MPI_Comm_size(int, int* s) { *s = 1; return 0; }
inline double MPI_Wtime() { return 0.0; }
inline int MPI_Bcast(void*, int, int, int, int) { return 0; }
inline int MPI_Reduce(const void* a, void* b, int n, int t, int, int, int) {
  std::memcpy(b, a, MPI_BYTES(n, t)); return 0; }
inline int MPI_Allreduce(const void* a, void* b, int n, int t, int, int) {
  std::memcpy(b, a, MPI_BYTES(n, t)); return 0; }
inline int MPI_Gatherv(const void* a, int n, int t, void* b, const int*, const int*,
                       int, int, int) { std::memcpy(b, a, MPI_BYTES(n, t)); return 0; }
""",
    "commonLib.h": r"""
#pragma once
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <unordered_map>
#include "mpi.h"
using namespace std;
#define MCW 0
#define TDVERSION "stand-in"
#define MAXLN 4096
enum DATA_TYPE { SHORT_TYPE, LONG_TYPE, FLOAT_TYPE };
""",
    # One-row rasters: HAND is 0 everywhere and catchment id is column + 1.
    "tiffIO.h": r"""
#pragma once
#include "commonLib.h"
extern int g_cols;
struct tiffIO {
  DATA_TYPE type;
  tiffIO(char*, DATA_TYPE t) : type(t) {}
  tiffIO(char*, DATA_TYPE t, float, tiffIO&) : type(t) {}
  long getTotalX() { return g_cols; }
  long getTotalY() { return 1; }
  double getdxA() { return 1; }
  double getdyA() { return 1; }
  DATA_TYPE getDatatype() { return type; }
  float getNodata() { return 0; }
  bool compareTiff(tiffIO&) { return true; }
  void read(long, long, long ny, long nx, void* p) {
    for (long i = 0; i < nx * ny; i++) {
      if (type == LONG_TYPE) ((int32_t*)p)[i] = (int32_t)i + 1;
      else ((float*)p)[i] = 0.0f;
    }
  }
  void write(long, long, long ny, long nx, void* p) {
    for (long i = 0; i < nx * ny; i++) printf("MAP %ld %.9g\n", i + 1, ((float*)p)[i]);
  }
};
""",
    "linearpart.h": r"""
#pragma once
#include "tiffIO.h"
struct tdpartition {
  long nx, ny;
  void* data;
  tdpartition(DATA_TYPE t, long x, long y, float fill) : nx(x), ny(y), data(calloc(x * y, 4)) {
    if (t == FLOAT_TYPE) for (long i = 0; i < x * y; i++) ((float*)data)[i] = fill;
  }
  int getnx() { return nx; }
  int getny() { return ny; }
  void localToGlobal(int, int, int& x, int& y) { x = 0; y = 0; }
  void savedxdyc(tiffIO&) {}
  void share() {}
  void* getGridPointer() { return data; }
  bool isNodata(long, long) { return false; }
  void getData(long i, long j, float& v) { v = ((float*)data)[j * nx + i]; }
  void getData(long i, long j, int32_t& v) { v = ((int32_t*)data)[j * nx + i]; }
  void setData(long i, long j, float v) { ((float*)data)[j * nx + i] = v; }
  void getdxdyc(long, double& dx, double& dy) { dx = 1; dy = 1; }
};
""",
    "createpart.h": r"""
#pragma once
#include "linearpart.h"
inline tdpartition* CreateNewPartition(DATA_TYPE t, long x, long y, double, double, float nd) {
  return new tdpartition(t, x, y, nd);
}
""",
    "main.cpp": r"""
#include <cstdlib>
int g_cols = 0;
int inundepth(char*, char*, char*, char*, char*, char*, char*);
int main(int, char** argv) {
  g_cols = atoi(argv[1]);
  char hand[] = "hand", catchment[] = "catch", map[] = "map";
  return inundepth(hand, catchment, nullptr, argv[2], argv[3], map, argv[4]);
}
""",
}

NODATA = -9999.0
THREE_ROWS = [(0, "0"), (1, "10"), (2, "20")]
# (case, forecast flow, [(stage, flow)], interpolated stage C++ reports)
CASES = [
    ("between two rows (control)", "15", THREE_ROWS, 1.5),
    ("equals an interior row, 10", "10", THREE_ROWS, NODATA),
    ("equals the top row, 20", "20", THREE_ROWS, NODATA),
    ("equals the first row, 0", "0", THREE_ROWS, NODATA),
    ("equals interior 12.3, float32 above it", "12.3", [(0, "0"), (1, "12.3"), (2, "20")], 1.0),
    ("equals interior 0.7, float32 below it", "0.7", [(0, "0"), (1, "0.7"), (2, "20")], 1.0),
    ("equals top 0.7, float32 below it", "0.7", [(0, "0"), (1, "0.5"), (2, "0.7")], NODATA),
    ("equals top 12.3, float32 above it", "12.3", [(0, "0"), (1, "10"), (2, "12.3")], 2.0),
]


def write_inputs(folder: Path) -> None:
    # CRLF: InunDepth's ftell/fseek on a text-mode file needs it under MinGW.
    forecast = ["id,flow"] + [f"{i},{c[1]}" for i, c in enumerate(CASES, 1)]
    table = ["Id,Stage_m,n,wet,bed,vol,slope,len,CatchArea_m2,xs,perim,rh,mann,Flow_m3s"]
    table += [
        f"{i},{stage},1,1,1,1,0.001,1,1,1,1,1,0.05,{flow}"
        for i, c in enumerate(CASES, 1)
        for stage, flow in c[2]
    ]
    for name, lines in (("forecast.csv", forecast), ("hydroprop.csv", table)):
        (folder / name).write_bytes(("\r\n".join(lines) + "\r\n").encode())


def main() -> int:
    compiler = os.environ.get("CXX") or shutil.which("g++") or shutil.which("c++")
    if not compiler:
        print("no C++ compiler: set CXX", file=sys.stderr)
        return 2
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        shutil.copyfile(SOURCE, folder / SOURCE.name)
        for name, text in STUBS.items():
            (folder / name).write_text(text)
        write_inputs(folder)
        binary = folder / "inundepth_boundary.exe"
        subprocess.run(
            [compiler, "-std=c++17", "-w", "-I.", "-o", binary.name, SOURCE.name, "main.cpp"],
            cwd=folder,
            check=True,
        )
        run = subprocess.run(
            [str(binary), str(len(CASES)), "forecast.csv", "hydroprop.csv", "depth.csv"],
            cwd=folder,
            check=True,
            capture_output=True,
            text=True,
        )
        rows = (folder / "depth.csv").read_text().split()[1:]
    stages = [float(row.split(",")[2]) for row in rows]
    cells = [float(line.split()[2]) for line in run.stdout.splitlines() if line.startswith("MAP ")]
    assert len(stages) == len(cells) == len(CASES), run.stdout

    changed = 0
    for (name, flow, _, expected), stage, cell in zip(CASES, stages, cells):
        # With HAND 0 a cell's depth is the stage; no depth leaves map nodata.
        mapped = cell < -1e38 if expected == NODATA else abs(cell - expected) < 1e-5
        ok = abs(stage - expected) < 1e-5 and mapped
        changed += not ok
        print(f"{'ok ' if ok else 'NEW'} Q={flow:>5}  stage={stage:>9g}  map={cell:>9.3g}  {name}")
    return 1 if changed else 0


if __name__ == "__main__":
    sys.exit(main())
