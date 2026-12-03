# SPDX-License-Identifier: GPL-3.0-only
"""Time taudem-fast against WhiteboxTools on the same terrains and host.

Usage: python bench/whitebox_bench.py WORKDIR NAME=DEM.tif[:REPEATS] ...

Each terrain is copied into WORKDIR/NAME and read once before timing. Each
repeat runs ``taudem-fast pipeline`` (fill, D8 with flat routing, area) and the
WhiteboxTools chain FillDepressions --fix_flats, D8Pointer and
D8FlowAccumulation --pntr. After the repeats it runs a plain FillDepressions
and an unchecked ``taudem-fast aread8 -nc`` once, for ``whitebox_compare.py``.
Wall time includes process launch; peak is the highest sampled RSS of the
process tree. Timings go to WORKDIR/timings.json.

TAUDEM_FAST_EXE and WHITEBOX_TOOLS_EXE override the executables; by default
they are found on PATH and in the ``whitebox`` Python package.
"""
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import psutil


def _wbt_default():
    try:
        import whitebox  # the package downloads and keeps the binary
    except ImportError:
        return shutil.which("whitebox_tools")
    exe = "whitebox_tools.exe" if os.name == "nt" else "whitebox_tools"
    return str(Path(whitebox.__file__).parent / exe)


TF = os.environ.get("TAUDEM_FAST_EXE") or shutil.which("taudem-fast")
WBT = os.environ.get("WHITEBOX_TOOLS_EXE") or _wbt_default()


def run(cmd):
    t0 = time.perf_counter()
    p = psutil.Popen([str(c) for c in cmd], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    peak = 0
    while p.poll() is None:
        try:
            rss = p.memory_info().rss + sum(c.memory_info().rss for c in p.children(recursive=True))
            peak = max(peak, rss)
        except psutil.Error:
            pass
        time.sleep(0.05)
    wall = time.perf_counter() - t0
    out = p.stdout.read().decode(errors="replace")
    if p.returncode != 0:
        raise SystemExit(f"FAILED {cmd}\n{out[-3000:]}")
    return wall, peak


def wbt(tool, **kw):
    args = [WBT, f"--run={tool}", "-v=false"]
    for k, v in kw.items():
        args.append(f"--{k}" if v is True else f"--{k}={v}")
    return args


def parse(spec):
    name, rest = spec.split("=", 1)
    head, _, tail = rest.rpartition(":")
    if head and tail.isdigit():
        return name, Path(head), int(tail)
    return name, Path(rest), 3


def main():
    if not TF or not WBT:
        raise SystemExit("taudem-fast or whitebox_tools not found; set TAUDEM_FAST_EXE / WHITEBOX_TOOLS_EXE")
    work = Path(sys.argv[1])
    work.mkdir(parents=True, exist_ok=True)
    results = []

    def record(**row):
        results.append(row)
        print(row, flush=True)
        (work / "timings.json").write_text(json.dumps(results, indent=1))

    for spec in sys.argv[2:]:
        name, src, reps = parse(spec)
        d = work / name
        d.mkdir(exist_ok=True)
        dem = d / "dem.tif"
        if not dem.exists():
            shutil.copy2(src, dem)
        dem.read_bytes()  # prefetch
        for r in range(reps):
            w, m = run([TF, "pipeline", "-z", dem, "-fel", d / "tf_fel.tif", "-p", d / "tf_p.tif",
                        "-sd8", d / "tf_sd8.tif", "-ad8", d / "tf_ad8.tif", "--mode", "in-memory",
                        "--profile-json", d / f"tf_profile_{r}.json"])
            record(terrain=name, tool="taudem-fast pipeline", rep=r, wall=w, peak=m)
            steps = [
                ("FillDepressions", wbt("FillDepressions", dem=dem, output=d / "wbt_fill_ff.tif", fix_flats=True)),
                ("D8Pointer", wbt("D8Pointer", dem=d / "wbt_fill_ff.tif", output=d / "wbt_pntr.tif")),
                ("D8FlowAccumulation", wbt("D8FlowAccumulation", input=d / "wbt_pntr.tif",
                                           output=d / "wbt_accum.tif", out_type="cells", pntr=True)),
            ]
            total, peak, parts = 0.0, 0, {}
            for label, cmd in steps:
                w, m = run(cmd)
                total += w
                peak = max(peak, m)
                parts[label] = w
            record(terrain=name, tool="WBT chain", rep=r, wall=total, peak=peak, parts=parts)
        w, m = run(wbt("FillDepressions", dem=dem, output=d / "wbt_fill.tif"))
        record(terrain=name, tool="WBT FillDepressions (no fix_flats)", rep=0, wall=w, peak=m)
        run([TF, "aread8", "-p", d / "tf_p.tif", "-ad8", d / "tf_ad8nc.tif", "-nc"])


if __name__ == "__main__":
    main()
