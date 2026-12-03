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


CASES = [  # whole-step seconds on CLB Slurm, fim-commander #694 qualification (Slurm job 79328)
    ("Middle Guadalupe · D8", 7275.0, 85.7),
    ("Upper Guadalupe · D8", 153.6, 14.1),
    ("Upper Guadalupe · D-infinity", 135.3, 30.5),
]


def fmt_s(s: float) -> str:
    if s >= 3600:
        return f"{s / 3600:.1f} h ({s:,.0f} s)"
    return f"{s:,.0f} s" if s >= 100 else f"{s:.1f} s"


def chart() -> str:
    """Per-basin time, each row scaled to its own C++ time (bars share no axis across rows)."""
    x0, x1 = 120, 1080
    width = x1 - x0
    rows = []
    for i, (name, cpp, fast) in enumerate(CASES):
        y = 214 + i * 128
        wf = max(width * fast / cpp, 6)
        speed = cpp / fast
        rows.append(f"""
  <text x="{x0}" y="{y - 14}" font-family="Arial, sans-serif" font-size="26" font-weight="bold" fill="{CREAM}">{name}</text>
  <text x="{x1}" y="{y - 14}" font-family="Arial, sans-serif" font-size="26" font-weight="bold" text-anchor="end" fill="{CREAM}">{speed:.0f}× faster</text>
  <rect x="{x0}" y="{y}" width="{width}" height="30" rx="4" fill="{CPP}"/>
  <text x="{x0 + 14}" y="{y + 22}" font-family="Arial, sans-serif" font-size="19" fill="#FFFFFF">C++ TauDEM  {fmt_s(cpp)}</text>
  <rect x="{x0}" y="{y + 34}" width="{wf:.1f}" height="30" rx="4" fill="{RUST}"/>
  <text x="{x0 + wf + 12:.1f}" y="{y + 56}" font-family="Arial, sans-serif" font-size="19" fill="{CREAM}">taudem-fast  {fmt_s(fast)}</text>""")
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1200 627" width="1200" height="627">
  {DEFS}
  <rect width="1200" height="627" fill="url(#bg)"/>
  <rect width="1200" height="627" fill="url(#circuit)" opacity="0.12"/>
  <rect x="80" y="36" width="1040" height="560" rx="14" fill="{NAVY}" fill-opacity="0.82" stroke="{GREEN}" stroke-opacity="0.5"/>
  <text x="{x0}" y="96" font-family="Arial, sans-serif" font-size="38" font-weight="bold" fill="{CREAM}">Same watersheds, a fraction of the time</text>
  <text x="{x0}" y="132" font-family="Arial, sans-serif" font-size="20" fill="{LIGHT_GREEN}">Whole delineation step on real lidar DEMs, CLB Slurm cluster. Each row is scaled to its C++ time.</text>
  <rect x="{x0}" y="150" width="16" height="16" rx="3" fill="{CPP}"/><text x="{x0 + 24}" y="164" font-family="Arial, sans-serif" font-size="17" fill="{CREAM}">C++ TauDEM</text>
  <rect x="{x0 + 160}" y="150" width="16" height="16" rx="3" fill="{RUST}"/><text x="{x0 + 184}" y="164" font-family="Arial, sans-serif" font-size="17" fill="{CREAM}">taudem-fast (Rust)</text>
  {''.join(rows)}
  <text x="{x1}" y="572" font-family="Arial, sans-serif" font-size="16" text-anchor="end" fill="{LIGHT_GREEN}">Link IDs identical · catchment areas within 1e-14 · github.com/gpt-cmdr/TauDEM-fast</text>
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
    print("ok")
