# SPDX-License-Identifier: GPL-3.0-only
"""Build the TauDEM-fast logo, social card and announcement images.

Usage: python -I docs/assets/make_brand.py <cog_path.txt>

The cog ring is the same path as the RAS Commander engine logos (fast-hdf,
fast-dss), so TauDEM-fast sits in that family. Outputs SVG sources next to this
file and PNG renders (cairosvg) for places that need a bitmap.
"""

from __future__ import annotations

import sys
import re
from pathlib import Path

import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
COG = Path(sys.argv[1]).read_text().strip()

NAVY, BLUE, GREEN, LIGHT_GREEN, CREAM = "#05386B", "#0B93C7", "#5CDB95", "#8EE4AF", "#EDF5E1"
RUST, RUST_LIGHT, RUST_DARK = "#E5652E", "#E5652E", "#B7410E"
CPP = "#4A8FCC"  # validated against NAVY with the dataviz palette checks

DEFS = f"""<defs>
    <linearGradient id="bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{NAVY}"/><stop offset="100%" stop-color="{BLUE}"/>
    </linearGradient>
    <pattern id="circuit" patternUnits="userSpaceOnUse" width="50" height="50" patternTransform="rotate(45)">
      <path d="M10,0 L10,50 M0,10 L50,10 M20,20 L30,20 L30,30 M40,10 L40,40 L30,40" fill="none" stroke="{GREEN}" stroke-width="0.5" stroke-opacity="0.3"/>
    </pattern>
    <clipPath id="disc"><circle cx="225" cy="150" r="98"/></clipPath>
  </defs>"""


def emblem() -> str:
    """Cog ring, terrain disc (contours + D8 stream network to an outlet) and name banner, in 450x300 space."""
    contours = []
    for i, r in enumerate(range(18, 130, 14)):
        rx, ry = r * 1.25, r * 0.95
        cx, cy = 232 - i * 1.5, 72 + i * 2.5
        contours.append(
            f'<ellipse cx="{cx}" cy="{cy}" rx="{rx}" ry="{ry}" fill="none" stroke="{GREEN}" '
            f'stroke-opacity="{0.10 + 0.025 * i:.3f}" stroke-width="1.2" '
            f'transform="rotate({-12 + i * 3} {cx} {cy})"/>'
        )
    # Stream network: Strahler-like widths growing downstream toward the outlet on the banner.
    streams = [
        ("M225,186 C226,170 231,160 230,146 C229,132 220,122 218,108 C216,94 222,80 224,64", 6.0),
        ("M230,146 C242,138 256,136 268,124 C278,114 290,110 300,104", 4.0),
        ("M218,108 C206,100 194,98 184,88 C176,80 168,76 160,74", 3.6),
        ("M268,124 C268,112 272,100 280,90", 2.2),
        ("M184,88 C186,78 190,70 196,62", 2.0),
        ("M226,166 C212,160 196,160 182,152 C170,146 158,146 146,142", 3.6),
        ("M182,152 C178,140 170,132 160,124", 2.0),
        ("M230,146 C236,124 248,108 252,92 C254,84 256,76 256,68", 2.4),
        ("M228,176 C242,172 258,174 272,166 C286,158 298,158 312,154", 3.0),
        ("M272,166 C276,154 286,146 298,140", 1.8),
        ("M218,108 C210,92 206,80 204,66", 1.8),
    ]
    net = "".join(
        f'<path d="{d}" fill="none" stroke="{GREEN}" stroke-width="{w}" stroke-linecap="round" stroke-linejoin="round"/>'
        for d, w in streams
    )
    return f"""
  <path d="{COG}" fill="{RUST_DARK}" stroke="{RUST_LIGHT}" stroke-width="2" stroke-linejoin="round"/>
  <circle cx="225" cy="150" r="100" fill="{NAVY}" stroke="{GREEN}" stroke-width="2"/>
  <g clip-path="url(#disc)">{''.join(contours)}<g opacity="0.95">{net}</g></g>
  <circle cx="225" cy="186" r="6" fill="{RUST}" stroke="{CREAM}" stroke-width="1.5"/>
  <rect x="55" y="185" width="340" height="50" fill="{NAVY}" stroke="{GREEN}" stroke-width="2" rx="2" ry="2"/>
  <circle cx="225" cy="186" r="6" fill="{RUST}" stroke="{CREAM}" stroke-width="1.5"/>
  <text x="225" y="222" font-family="Arial, sans-serif" font-size="36" font-weight="bold" text-anchor="middle" fill="{CREAM}">TAUDEM-FAST</text>"""


def logo() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 450 300" width="450" height="300">
  <!-- TauDEM-fast: RAS Commander engine family (rust cog), terrain contours and a stream network draining to an outlet -->
  {DEFS}
  <rect width="450" height="300" fill="url(#bg)"/>
  <rect width="450" height="300" fill="url(#circuit)" opacity="0.2"/>
  {emblem()}
  <rect x="62" y="263" width="76" height="24" rx="12" ry="12" fill="{RUST}"/>
  <text x="100" y="280" font-family="Arial, sans-serif" font-size="14" font-weight="bold" text-anchor="middle" fill="#FFFFFF">RUST</text>
  <text x="150" y="281" font-family="Arial, sans-serif" font-size="17" font-style="italic" fill="{LIGHT_GREEN}">Fast TauDEM terrain engine</text>
</svg>
"""


def social() -> str:
    """1200x627 link-preview card: the emblem at 2x, the pill and tagline below."""
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 627" width="1200" height="627">
  {DEFS}
  <rect width="1200" height="627" fill="url(#bg)"/>
  <rect width="1200" height="627" fill="url(#circuit)" opacity="0.2"/>
  <g transform="translate(173,-34) scale(1.9)">{emblem()}</g>
  <rect x="268" y="540" width="140" height="48" rx="24" ry="24" fill="{RUST}"/>
  <text x="338" y="573" font-family="Arial, sans-serif" font-size="28" font-weight="bold" text-anchor="middle" fill="#FFFFFF">RUST</text>
  <text x="428" y="575" font-family="Arial, sans-serif" font-size="34" font-style="italic" fill="{LIGHT_GREEN}">Watershed delineation, minutes not hours</text>
</svg>
"""


CASES = [  # bench/results/clb-t3-real-lidar-2026-11.md: PitRemove -> D8FlowDir -> AreaD8 with writes,
    # one 6-core machine, best C++ MPI rank count (1/4/6) vs best taudem-fast configuration.
    # The speedup labels are the report's own (computed from unrounded times).
    ("Spring Creek, IL", "56 M cells", 279.7, 2.53, "111×"),
    ("HEC-RAS 7.0 example terrain mosaic", "83 M cells", 1035.9, 4.60, "225×"),
    ("Muncie, IN (HEC-RAS example)", "36 M cells, 73% flat", 1951.2, 1.85, "1,054×"),
    ("Lake Maurepas, LA (FEMA eBFE)", "608 M cells", 10798.0, 31.38, "> 344×"),
]


def fmt_s(s: float) -> str:
    if s >= 3600:
        return f"{s / 3600:.1f} h"
    if s >= 100:
        return f"{s:,.0f} s"
    return f"{s:.1f} s"


def chart() -> str:
    """Per-terrain time, each row scaled to its own C++ time (bars share no axis across rows)."""
    x0, x1 = 120, 1080
    width = x1 - x0
    font = 'font-family="Arial, sans-serif"'
    rows = []
    for i, (name, note, cpp, fast, speed) in enumerate(CASES):
        y = 214 + i * 92
        wf = max(width * fast / cpp, 6)
        cpp_label = f"C++ TauDEM  stopped at the {fmt_s(cpp)} cap" if speed.startswith(">") else f"C++ TauDEM  {fmt_s(cpp)}"
        rows.append(f"""
  <text x="{x0}" y="{y - 10}" {font} font-size="22" font-weight="bold" fill="{CREAM}">{name}<tspan font-weight="normal" font-size="17" fill="{LIGHT_GREEN}">   {note}</tspan></text>
  <text x="{x1}" y="{y - 10}" {font} font-size="22" font-weight="bold" text-anchor="end" fill="{CREAM}">{speed} faster</text>
  <rect x="{x0}" y="{y}" width="{width}" height="24" rx="4" fill="{CPP}"/>
  <text x="{x0 + 12}" y="{y + 18}" {font} font-size="16" fill="#FFFFFF">{cpp_label}</text>
  <rect x="{x0}" y="{y + 28}" width="{wf:.1f}" height="24" rx="4" fill="{RUST}"/>
  <text x="{x0 + wf + 10:.1f}" y="{y + 46}" {font} font-size="16" fill="{CREAM}">taudem-fast  {fmt_s(fast)}</text>""")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 627" width="1200" height="627">
  {DEFS}
  <rect width="1200" height="627" fill="url(#bg)"/>
  <rect width="1200" height="627" fill="url(#circuit)" opacity="0.12"/>
  <rect x="80" y="30" width="1040" height="572" rx="14" fill="{NAVY}" fill-opacity="0.82" stroke="{GREEN}" stroke-opacity="0.5"/>
  <text x="{x0}" y="86" {font} font-size="36" font-weight="bold" fill="{CREAM}">Same terrain, a fraction of the time</text>
  <text x="{x0}" y="118" {font} font-size="18" fill="{LIGHT_GREEN}">Fill, flow direction and flow accumulation on real lidar terrains. Each row is scaled to its C++ time.</text>
  <rect x="{x0}" y="136" width="16" height="16" rx="3" fill="{CPP}"/><text x="{x0 + 24}" y="150" {font} font-size="16" fill="{CREAM}">C++ TauDEM 5 (best of 1, 4, 6 MPI ranks)</text>
  <rect x="{x0 + 360}" y="136" width="16" height="16" rx="3" fill="{RUST}"/><text x="{x0 + 384}" y="150" {font} font-size="16" fill="{CREAM}">taudem-fast (Rust, 6 threads)</text>
  {''.join(rows)}
  <text x="{x1}" y="586" {font} font-size="15" text-anchor="end" fill="{LIGHT_GREEN}">Same 6-core Intel i9-11900 machine, outputs written · github.com/gpt-cmdr/TauDEM-fast/tree/main/bench/results</text>
</svg>
"""


WBT = "#9085E9"  # violet; validated against NAVY and RUST with the dataviz palette checks

WBT_CASES = [  # bench/results/whitebox-2026-12.md: medians on one 8-core workstation.
    # (name, cells, WhiteboxTools s, taudem-fast s, speedup, TauDEM stream cells within 3 cells of a WBT stream)
    ("Spring Creek, IL", "56 M cells", 7.48, 2.08, "3.6×", "90%"),
    ("HEC-RAS 7.0 example terrain mosaic", "83 M cells", 18.26, 3.88, "4.7×", "87%"),
    ("Muncie, IN (HEC-RAS example)", "36 M cells, 73% flat", 17.47, 1.77, "9.9×", "36%"),
    ("Lake Maurepas, LA (FEMA eBFE)", "608 M cells", 370.11, 35.24, "10.5×", "58%"),
]


def whitebox_card() -> str:
    """taudem-fast vs WhiteboxTools: time per terrain (each row scaled to its WhiteboxTools time)."""
    x0, x1 = 120, 1080
    width = x1 - x0
    font = 'font-family="Arial, sans-serif"'
    rows = []
    for i, (name, note, wbt, fast, speed, near) in enumerate(WBT_CASES):
        y = 206 + i * 84
        wf = max(width * fast / wbt, 6)
        rows.append(f"""
  <text x="{x0}" y="{y - 10}" {font} font-size="21" font-weight="bold" fill="{CREAM}">{name}<tspan font-weight="normal" font-size="16" fill="{LIGHT_GREEN}">   {note} · {near} of TauDEM streams within 3 cells</tspan></text>
  <text x="{x1}" y="{y - 10}" {font} font-size="21" font-weight="bold" text-anchor="end" fill="{CREAM}">{speed} faster</text>
  <rect x="{x0}" y="{y}" width="{width}" height="22" rx="4" fill="{WBT}"/>
  <text x="{x0 + 12}" y="{y + 16}" {font} font-size="15" fill="#FFFFFF">WhiteboxTools  {fmt_s(wbt)}</text>
  <rect x="{x0}" y="{y + 26}" width="{wf:.1f}" height="22" rx="4" fill="{RUST}"/>
  <text x="{x0 + wf + 10:.1f}" y="{y + 42}" {font} font-size="15" fill="{CREAM}">taudem-fast  {fmt_s(fast)}</text>""")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 627" width="1200" height="627">
  {DEFS}
  <rect width="1200" height="627" fill="url(#bg)"/>
  <rect width="1200" height="627" fill="url(#circuit)" opacity="0.12"/>
  <rect x="80" y="30" width="1040" height="572" rx="14" fill="{NAVY}" fill-opacity="0.82" stroke="{GREEN}" stroke-opacity="0.5"/>
  <text x="{x0}" y="84" {font} font-size="34" font-weight="bold" fill="{CREAM}">Faster than WhiteboxTools, and still TauDEM's answer</text>
  <text x="{x0}" y="114" {font} font-size="17" fill="{LIGHT_GREEN}">Fill, flow direction and flow accumulation. Each row is scaled to its WhiteboxTools time.</text>
  <rect x="{x0}" y="130" width="16" height="16" rx="3" fill="{WBT}"/><text x="{x0 + 24}" y="144" {font} font-size="16" fill="{CREAM}">WhiteboxTools 2.4 (FillDepressions, D8Pointer, D8FlowAccumulation)</text>
  <rect x="{x0 + 590}" y="130" width="16" height="16" rx="3" fill="{RUST}"/><text x="{x0 + 614}" y="144" {font} font-size="16" fill="{CREAM}">taudem-fast 0.1.1, 8 threads</text>
  {''.join(rows)}
  <text x="{x0}" y="548" {font} font-size="17" fill="{CREAM}">taudem-fast matches C++ TauDEM on every cell. WhiteboxTools fills edges, routes flats and breaks ties differently.</text>
  <text x="{x1}" y="582" {font} font-size="14" text-anchor="end" fill="{LIGHT_GREEN}">One 8-core Intel i9-11900KF workstation, outputs written · github.com/gpt-cmdr/TauDEM-fast/tree/main/bench/results</text>
</svg>
"""


def install_card() -> str:
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 627" width="1200" height="627">
  {DEFS}
  <rect width="1200" height="627" fill="url(#bg)"/>
  <rect width="1200" height="627" fill="url(#circuit)" opacity="0.2"/>
  <g transform="translate(10,70) scale(1.25)">{emblem()}</g>
  <text x="590" y="150" font-family="Arial, sans-serif" font-size="40" font-weight="bold" fill="{CREAM}">Now the default in</text>
  <text x="590" y="200" font-family="Arial, sans-serif" font-size="40" font-weight="bold" fill="{CREAM}">RAS &amp; HMS Commander</text>
  <rect x="590" y="236" width="540" height="120" rx="10" fill="#000" fill-opacity="0.85"/>
  <text x="614" y="284" font-family="Consolas, monospace" font-size="27" fill="{GREEN}">$ pip install -U \\</text>
  <text x="614" y="328" font-family="Consolas, monospace" font-size="27" fill="{GREEN}">  ras-commander hms-commander</text>
  <text x="590" y="404" font-family="Arial, sans-serif" font-size="23" fill="{LIGHT_GREEN}">taudem-fast installs with them on Windows and Linux.</text>
  <text x="590" y="440" font-family="Arial, sans-serif" font-size="23" fill="{LIGHT_GREEN}">No download, no PATH setup, no MPI.</text>
  <text x="590" y="476" font-family="Arial, sans-serif" font-size="23" fill="{LIGHT_GREEN}">Anything not yet ported runs on C++ TauDEM.</text>
</svg>
"""


EDGE = shutil.which("msedge") or r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"


def write(name: str, svg: str, scale: float = 1.0) -> None:
    """Save the SVG source and a PNG rendered by headless Edge at ``scale``."""
    src = HERE / f"{name}.svg"
    src.write_text(svg, encoding="utf-8")
    w, h = (int(v) for v in re.search(r'width="(\d+)" height="(\d+)"', svg).groups())
    html = (f'<!doctype html><html><body style="margin:0;background:transparent">'
            f'<img src="{src.as_uri()}" width="{w}" height="{h}" style="display:block"></body></html>')
    with tempfile.TemporaryDirectory() as tmp:
        page = Path(tmp) / "page.html"
        page.write_text(html, encoding="utf-8")
        subprocess.run([EDGE, "--headless=new", "--disable-gpu", "--hide-scrollbars",
                        f"--user-data-dir={tmp}", f"--force-device-scale-factor={scale}",
                        f"--window-size={w},{h}", f"--screenshot={HERE / (name + '.png')}",
                        page.as_uri()], check=True, capture_output=True, timeout=120)


if __name__ == "__main__":
    write("taudem-fast_logo", logo(), scale=2)
    write("taudem-fast_social", social())
    write("announcement/taudem-fast_benchmarks", chart())
    write("announcement/taudem-fast_default-install", install_card())
    write("announcement/taudem-fast_vs-whitebox", whitebox_card())
    print("ok")
