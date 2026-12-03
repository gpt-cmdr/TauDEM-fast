"""Write a fixture of MSVCR120 ``%W.Pf`` results for taudem-fast's DBF formatter.

TauDEM 5.3.7 on Windows writes StreamNet DBF numbers through GDAL 2.1
(``gdal201.dll``), which formats them with the pre-UCRT ``msvcr120.dll``.
This script calls that DLL's ``_snprintf`` directly (Windows only) and writes
``bits<TAB>width<TAB>precision<TAB>text`` lines, which the ignored Rust test
``msvcr120_fixed_matches_a_crt_fixture`` checks:

    python bench/msvcr120_fixture.py %TEMP%\\msvcr120.tsv --count 200000
    set TAUDEM_MSVCR120_FIXTURE=%TEMP%\\msvcr120.tsv
    cargo test --release --lib msvcr120_fixed_matches_a_crt_fixture -- --ignored
"""

from __future__ import annotations

import argparse
import ctypes
import math
import random
import struct
from pathlib import Path

# The StreamNet DBF real fields: Length, DSContArea, StraightL, USContArea and
# DOUT* are N 16.1, strmDrop N 16.2, Slope N 16.12.
FORMATS = [(16, 1), (16, 2), (16, 12), (0, 0), (0, 6)]


def crt(path: str):
    dll = ctypes.CDLL(path)
    snprintf = dll._snprintf
    snprintf.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_char_p, ctypes.c_double]
    buffer = ctypes.create_string_buffer(1024)

    def fmt(value: float, width: int, precision: int) -> str:
        snprintf(buffer, len(buffer), b"%%%d.%df" % (width, precision), value)
        return buffer.value.decode()

    return fmt


def f32(value: float) -> float:
    return struct.unpack("<f", struct.pack("<f", value))[0]


def values(count: int, rng: random.Random):
    for _ in range(count):
        kind = rng.randrange(8)
        if kind == 0:  # any magnitude
            yield rng.uniform(-1, 1) * 10.0 ** rng.randint(-14, 18)
        elif kind == 1:  # f32 drop / cell-multiple length, like Slope
            drop = f32(rng.uniform(0, 200))
            yield drop / (rng.randint(1, 400) * rng.choice([1.0, 30.0, 10.0, 2**0.5 * 30.0]))
        elif kind == 2:  # near a decimal tie at a field precision, +- a few ulps
            precision = rng.choice([1, 2, 6, 12])
            tie = (rng.randrange(10**8) + 0.5) / 10**precision
            for _ in range(rng.randint(-3, 3)):
                tie = math.nextafter(tie, math.inf)
            yield tie
        elif kind == 3:  # binary-exact decimal ties (odd / 2^k)
            k = rng.randint(1, 30)
            yield rng.randrange(1, 2**20, 2) / 2**k
        elif kind == 4:  # f32 areas, elevations, distances
            yield float(f32(rng.uniform(0, 1e7)))
        elif kind == 6:  # short mantissas: many exact 17-digit ties
            bits = rng.randint(1, 53)
            yield math.ldexp(rng.randrange(2 ** (bits - 1), 2**bits) | 1, rng.randint(-120, 80))
        elif kind == 7:  # subnormal to huge
            yield math.ldexp(rng.random(), rng.randint(-1074, 1023))
        else:  # random bit patterns of finite doubles
            bits = rng.getrandbits(64)
            value = struct.unpack("<d", struct.pack("<Q", bits))[0]
            if math.isfinite(value):
                yield value


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("output", type=Path)
    parser.add_argument("--count", type=int, default=100_000)
    parser.add_argument("--seed", type=int, default=6)
    parser.add_argument("--dll", default=r"C:\Windows\System32\msvcr120.dll")
    args = parser.parse_args()
    fmt = crt(args.dll)
    rng = random.Random(args.seed)
    lines = 0
    with args.output.open("w", encoding="ascii", newline="\n") as out:
        for value in values(args.count, rng):
            bits = struct.unpack("<Q", struct.pack("<d", value))[0]
            for width, precision in FORMATS:
                out.write(f"{bits:016x}\t{width}\t{precision}\t{fmt(value, width, precision)}\n")
                lines += 1
    print(f"{lines} lines -> {args.output}")


if __name__ == "__main__":
    main()
