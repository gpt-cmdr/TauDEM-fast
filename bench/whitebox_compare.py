# SPDX-License-Identifier: GPL-3.0-only
"""Compare taudem-fast outputs (identical to C++ TauDEM's) with WhiteboxTools'.

Usage: python bench/whitebox_compare.py WORKDIR/NAME [...]

Reads the files ``whitebox_bench.py`` leaves in each terrain folder and prints
one JSON line per terrain (also saved to WORKDIR/compare.json):

* fill: plain FillDepressions against taudem-fast fel, cell by cell;
* directions: D8Pointer (run on the --fix_flats fill) mapped to TauDEM codes
  against p, split into sloping cells (a strictly lower neighbour on fel) and
  flat cells, and restricted to cells whose fill is the same in both tools and
  whose steepest neighbour is unique (no tie);
* the elevation FillDepressions --fix_flats adds over the plain fill;
* area: D8FlowAccumulation against unchecked aread8 (-nc), and stream cells at
  1 km2 contributing area, exactly and within 1, 3 and 10 cells.
"""
import json, sys
from pathlib import Path
import numpy as np
import rasterio

# WhiteboxTools pointer (1 NE, 2 E, 4 SE, 8 S, 16 SW, 32 W, 64 NW, 128 N) -> TauDEM (1 E .. 8 SE, counter-clockwise)
WBT2TAU = np.zeros(256, np.uint8)
for w, t in {1: 2, 2: 1, 4: 8, 8: 7, 16: 6, 32: 5, 64: 4, 128: 3}.items():
    WBT2TAU[w] = t


def read(p):
    with rasterio.open(p) as ds:
        a = ds.read(1)
        return a, ds.nodata, ds


def has_lower_neighbor(z, valid):
    """True where a valid cell has a strictly lower valid 8-neighbour (a 'steep' cell for D8)."""
    h, w = z.shape
    out = np.zeros_like(valid)
    for dy in (-1, 0, 1):
        for dx in (-1, 0, 1):
            if dy == 0 and dx == 0:
                continue
            ys = slice(max(dy, 0), h + min(dy, 0)); yd = slice(max(-dy, 0), h + min(-dy, 0))
            xs = slice(max(dx, 0), w + min(dx, 0)); xd = slice(max(-dx, 0), w + min(-dx, 0))
            nb, nv = z[ys, xs], valid[ys, xs]
            out[yd, xd] |= nv & (nb < z[yd, xd])
    return out & valid


def unique_steepest(z, valid, dx, dy, block=1024):
    """True where the steepest downslope 8-neighbour is unique (no tie)."""
    h, w = z.shape
    out = np.zeros((h, w), bool)
    dd = (dx * dx + dy * dy) ** 0.5
    offs = [(-1, -1, dd), (-1, 0, dy), (-1, 1, dd), (0, -1, dx), (0, 1, dx), (1, -1, dd), (1, 0, dy), (1, 1, dd)]
    for r0 in range(0, h, block):
        r1 = min(h, r0 + block)
        a0, a1 = max(0, r0 - 1), min(h, r1 + 1)
        zz = np.pad(z[a0:a1].astype(np.float64), 1, constant_values=np.nan)
        vv = np.pad(valid[a0:a1], 1, constant_values=False)
        zz[~vv] = np.nan
        c0 = r0 - a0 + 1
        n = r1 - r0
        centre = zz[c0:c0 + n, 1:w + 1]
        slopes = np.stack([(centre - zz[c0 + oy:c0 + oy + n, 1 + ox:w + 1 + ox]) / dist for oy, ox, dist in offs])
        slopes = np.nan_to_num(slopes, nan=-np.inf)
        mx = slopes.max(axis=0)
        cnt = (slopes == mx).sum(axis=0)
        out[r0:r1] = (mx > 0) & (cnt == 1)
    return out & valid


def dilate(m, k):
    h, w = m.shape
    for _ in range(k):
        o = m.copy()
        o[1:] |= m[:-1]; o[:-1] |= m[1:]
        m2 = o.copy()
        m2[:, 1:] |= o[:, :-1]; m2[:, :-1] |= o[:, 1:]
        m = m2
    return m


def pct(a, b):
    return round(100.0 * a / b, 3) if b else None


def fix_flats_raise(d: Path):
    """How far FillDepressions --fix_flats raised cells above the plain fill."""
    top = raised = big = n = 0
    with rasterio.open(d / "wbt_fill.tif") as a, rasterio.open(d / "wbt_fill_ff.tif") as b:
        for r0 in range(0, a.height, 2048):
            win = rasterio.windows.Window(0, r0, a.width, min(2048, a.height - r0))
            x, y = a.read(1, window=win), b.read(1, window=win)
            inc = (y - x)[x != a.nodata]
            if inc.size:
                top = max(top, float(inc.max()))
            raised += int((inc > 0).sum())
            big += int((inc > 0.5).sum())
            n += inc.size
    return {"fix_flats_max_raise": top, "fix_flats_raised_pct": pct(raised, n),
            "fix_flats_raised_over_half_unit_pct": pct(big, n)}


def compare(d: Path):
    r = {"terrain": d.name}
    r.update(fix_flats_raise(d))
    fel, fnd, ds = read(d / "tf_fel.tif")
    valid = fel != fnd
    gx, gy = abs(ds.transform.a), abs(ds.transform.e)
    wf, wnd, _ = read(d / "wbt_fill.tif")
    wvalid = wf != wnd
    both = valid & wvalid
    diff = np.abs(wf[both].astype(np.float64) - fel[both])
    r["valid_cells"] = int(valid.sum())
    r["fill_mask_mismatch"] = int((valid ^ wvalid).sum())
    r["fill_exact_pct"] = pct(int((diff == 0).sum()), int(both.sum()))
    r["fill_max_abs_diff"] = float(diff.max()) if diff.size else 0.0
    r["fill_cells_diff_gt_1mm"] = int((diff > 0.001).sum())
    r["fill_wbt_higher_cells"] = int((both & (wf > fel)).sum())
    r["fill_wbt_lower_cells"] = int((both & (wf < fel)).sum())
    fill_same = both & (wf == fel)
    del wf, diff, wvalid, both

    steep = has_lower_neighbor(fel, valid)
    flat = valid & ~steep
    uniq = unique_steepest(fel, valid, gx, gy)
    r["steep_tied_pct"] = pct(int((steep & ~uniq).sum()), int(steep.sum()))
    r["flat_cells"] = int(flat.sum()); r["flat_pct"] = pct(r["flat_cells"], r["valid_cells"])
    del fel

    p, pnd, _ = read(d / "tf_p.tif")
    pv = (p >= 1) & (p <= 8)
    wp, _, _ = read(d / "wbt_pntr.tif")
    wpi = np.clip(np.nan_to_num(wp, nan=0), 0, 255).astype(np.uint8)
    wmap = WBT2TAU[wpi]
    del wp, wpi
    same = pv & (wmap == p)
    for label, m in (("all", pv), ("steep", pv & steep), ("flat", pv & flat),
                     ("steep_same_fill", pv & steep & fill_same), ("flat_same_fill", pv & flat & fill_same),
                     ("steep_unique_same_fill", pv & uniq & fill_same)):
        r[f"dir_agree_{label}_pct"] = pct(int((same & m).sum()), int(m.sum()))
    r["wbt_no_flow_where_taudem_flows"] = int((pv & (wmap == 0)).sum())
    del p, wmap, same

    ck, cknd, _ = read(d / "tf_ad8.tif")
    r["taudem_edge_contaminated_cells"] = int((pv & (ck == cknd)).sum())
    del ck
    ad8, and_, ads = read(d / "tf_ad8nc.tif")  # unchecked area, like WBT
    av = ad8 != and_
    acc, cnd, _ = read(d / "wbt_accum.tif")
    cv = acc != cnd
    cmp = av & cv
    r["acc_exact_pct"] = pct(int((acc[cmp] == ad8[cmp]).sum()), int(cmp.sum()))
    # stream cells at 1 km^2 contributing area
    t = ads.transform
    unit = ads.crs.linear_units_factor[1] if ads.crs else 1.0
    cell_m2 = abs(t.a * t.e) * unit * unit
    thresh = 1e6 / cell_m2
    r["stream_threshold_cells"] = round(thresh)
    a = av & (ad8 >= thresh)
    b = av & cv & (acc >= thresh)
    r["streams_taudem_cells"] = int(a.sum())
    r["streams_wbt_cells"] = int(b.sum())
    r["streams_jaccard"] = round(float((a & b).sum() / max((a | b).sum(), 1)), 4)
    r["streams_taudem_also_wbt_pct"] = pct(int((a & b).sum()), int(a.sum()))
    for k in (1, 3, 10):
        r[f"streams_taudem_within_{k}_of_wbt_pct"] = pct(int((a & dilate(b, k)).sum()), int(a.sum()))
        r[f"streams_wbt_within_{k}_of_taudem_pct"] = pct(int((b & dilate(a, k)).sum()), int(b.sum()))
    # same total area reaching the same outlet: compare max accumulation
    r["max_acc_taudem"] = float(ad8[av].max()); r["max_acc_wbt"] = float(acc[cv].max())
    return r


if __name__ == "__main__":
    out = [compare(Path(x)) for x in sys.argv[1:]]
    for r in out:
        print(json.dumps(r))
    Path(sys.argv[1]).parent.joinpath("compare.json").write_text(json.dumps(out, indent=1))
