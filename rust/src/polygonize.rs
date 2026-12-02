// SPDX-License-Identifier: GPL-3.0-only
//! Catchment polygons from a label raster, equal after normalization to
//! `rasterio.features.shapes(connectivity=4)` followed by
//! `geopandas.dissolve(by=label)` (see `docs/rust-port/SCOPE-DELINEATE.md`,
//! section 2.2).
//!
//! Every unit cell edge between a cell of label `L` and a cell that is not `L`
//! is a boundary edge of `L`, directed so that `L` lies on its left in
//! geographic (north-up) coordinates. At each grid vertex the four cells around
//! it decide, for each label among them, how its incoming and outgoing edges
//! pair up (a 16-case table). Where two cells of `L` meet only diagonally the
//! walk turns left, keeping them apart as 4-connectivity requires. Only
//! vertices where the walk turns are kept.
//!
//! The raster is traced in bands of vertex rows, independently and in
//! parallel. Horizontal runs never leave a row; vertical runs that cross a
//! band seam are left as seam links, which a global pass resolves. A band
//! needs its own cell rows and the one above, so the same tracer serves
//! out-of-core tiles. Closed cycles are split at repeated (pinch) vertices,
//! classified by signed integer area into shells and holes, and holes are
//! assigned to the smallest shell of their label containing a point inside
//! them: one `Polygon` per label with one shell, a `MultiPolygon` otherwise.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use rayon::prelude::*;

/// The label of a cell outside every catchment.
pub const BACKGROUND: i32 = -1;

const E: u8 = 0;
const N: u8 = 1;
const W: u8 = 2;
const S: u8 = 3;

/// Boundary passes through a vertex for a label, by the 4-bit mask of which
/// of its NW, NE, SW and SE cells hold the label (`nw << 3 | ne << 2 | sw << 1
/// | se`): up to two `(in, out)` direction pairs, `u8::MAX` when absent.
const PASSES: [[(u8, u8); 2]; 16] = {
    const X: (u8, u8) = (u8::MAX, u8::MAX);
    [
        [X, X],      // 0000
        [(W, S), X], // se
        [(N, W), X], // sw
        [(W, W), X], // sw se
        [(S, E), X], // ne
        [(S, S), X], // ne se
        // ne sw: saddle, each cell keeps its own corner (left turns).
        [(S, E), (N, W)],
        [(S, W), X], // ne sw se
        [(E, N), X], // nw
        // nw se: saddle.
        [(E, N), (W, S)],
        [(N, N), X], // nw sw
        [(W, N), X], // nw sw se
        [(E, E), X], // nw ne
        [(E, S), X], // nw ne se
        [(N, E), X], // nw ne sw
        [X, X],      // all four
    ]
};

/// A closed boundary cycle's vertices, and whether it may pinch.
type Cycle = (Vec<[u32; 2]>, bool);

/// Where a traced boundary run leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    None,
    /// A corner of the same band.
    Corner(u32),
    /// The southward edge leaving the band's bottom at a column.
    DownS(u32),
    /// The northward edge leaving the band's top at a column.
    UpN(u32),
    /// The southward edge entering the band's top at a column (a source only).
    FromTopS(u32),
}

/// One band's corners and the links that cross its seams.
struct Band {
    corners: Vec<[u32; 2]>,
    labels: Vec<i32>,
    /// Corners at saddle vertices, where a cycle may pass twice.
    saddle: Vec<bool>,
    next: Vec<Link>,
    /// The target of the southward edge entering the band's top at a column.
    top_s: HashMap<u32, Link>,
    /// The target of the northward edge entering the band's bottom at a column.
    bottom_n: HashMap<u32, Link>,
    stats: Vec<(i32, LabelStats)>,
}

/// Cell count and edge contamination of one label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LabelStats {
    pub cells: u64,
    pub edge_contaminated: bool,
}

/// A polygon in grid-corner coordinates `(column, row)`: an exterior ring and
/// its holes, each closed implicitly (the first vertex is not repeated).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridPolygon {
    pub exterior: Vec<[u32; 2]>,
    pub holes: Vec<Vec<[u32; 2]>>,
}

/// The dissolved polygon of one label.
#[derive(Clone, Debug)]
pub struct Catchment {
    pub label: i32,
    /// One element for a `Polygon`, more for a `MultiPolygon`.
    pub polygons: Vec<GridPolygon>,
    pub stats: LabelStats,
}

/// A source of masked label rows.
pub trait LabelRows: Sync {
    /// Fills `labels` (and `edge`) with rows `row..row + rows` of the grid,
    /// `rows * width` cells each: a label `>= 0`, or [`BACKGROUND`] for a cell
    /// outside every catchment; `edge` marks edge-contaminated cells. The
    /// first `halo_rows` rows are context that another band owns: across one
    /// [`polygonize`] call every grid row is read exactly once outside a halo.
    fn read(
        &self,
        row: usize,
        rows: usize,
        halo_rows: usize,
        labels: &mut [i32],
        edge: &mut [bool],
    ) -> Result<(), String>;
}

/// An in-memory [`LabelRows`].
pub struct MemoryLabels<'a> {
    pub width: usize,
    pub labels: &'a [i32],
    /// Edge-contaminated cells; none when empty.
    pub edge: &'a [bool],
}

impl LabelRows for MemoryLabels<'_> {
    fn read(
        &self,
        row: usize,
        rows: usize,
        _halo_rows: usize,
        labels: &mut [i32],
        edge: &mut [bool],
    ) -> Result<(), String> {
        let range = row * self.width..(row + rows) * self.width;
        labels.copy_from_slice(&self.labels[range.clone()]);
        if self.edge.is_empty() {
            edge.fill(false);
        } else {
            edge.copy_from_slice(&self.edge[range]);
        }
        Ok(())
    }
}

/// The default number of vertex rows of a band: about four bands per
/// thread, at most `16 MiB` of labels each and at least 16 rows.
pub fn default_band_rows(width: usize, height: usize) -> usize {
    let threads = rayon::current_num_threads().max(1);
    let by_threads = (height + 1).div_ceil(4 * threads);
    let by_memory = (16 << 20) / (5 * width.max(1));
    by_threads.min(by_memory).max(16)
}

/// Traces every label's boundary and dissolves it, bands of `band_rows`
/// vertex rows in parallel. Labels come back in ascending order.
pub fn polygonize(
    width: usize,
    height: usize,
    source: &dyn LabelRows,
    band_rows: usize,
) -> Result<Vec<Catchment>, String> {
    let vertex_rows = height + 1;
    let band_rows = band_rows.max(1);
    polygonize_bands(
        width,
        height,
        vertex_rows.div_ceil(band_rows),
        source,
        None,
        |b| {
            let start = b * band_rows;
            start..(start + band_rows).min(vertex_rows)
        },
    )
}

/// Trace a contiguous partition of the vertex rows, supplied in ascending
/// order. This allows stripes to end exactly at raster tile boundaries.
pub fn polygonize_bands(
    width: usize,
    height: usize,
    count: usize,
    source: &dyn LabelRows,
    graph_bytes: Option<usize>,
    rows: impl Fn(usize) -> std::ops::Range<usize> + Sync,
) -> Result<Vec<Catchment>, String> {
    let budget = graph_bytes.map(|limit| GraphBudget::new(0, limit));
    polygonize_bands_budgeted(width, height, count, source, budget.as_ref(), rows)
}

/// Memory admission for the corner graph, including the caller's fixed reserve.
pub struct GraphBudget {
    hard: usize,
    used: AtomicUsize,
    peak: AtomicUsize,
}

impl GraphBudget {
    pub fn new(reserve: usize, hard: usize) -> Self {
        Self {
            hard,
            used: AtomicUsize::new(reserve),
            peak: AtomicUsize::new(reserve),
        }
    }

    pub fn peak_bytes(&self) -> usize {
        self.peak.load(Relaxed)
    }

    fn charge(&self, bytes: usize) -> Result<(), String> {
        let mut used = self.used.load(Relaxed);
        loop {
            let needed = used.saturating_add(bytes);
            if needed > self.hard {
                return Err(format!(
                    "catchment boundary graph needs at least {needed} bytes, above the memory ceiling ({} bytes)",
                    self.hard
                ));
            }
            match self
                .used
                .compare_exchange_weak(used, needed, Relaxed, Relaxed)
            {
                Ok(_) => {
                    self.peak.fetch_max(needed, Relaxed);
                    return Ok(());
                }
                Err(current) => used = current,
            }
        }
    }
}

/// Trace vertex bands while measuring and bounding the corner graph.
pub fn polygonize_bands_budgeted(
    width: usize,
    height: usize,
    count: usize,
    source: &dyn LabelRows,
    budget: Option<&GraphBudget>,
    rows: impl Fn(usize) -> std::ops::Range<usize> + Sync,
) -> Result<Vec<Catchment>, String> {
    if width == 0 || height == 0 || width >= u32::MAX as usize || height >= u32::MAX as usize {
        return Err("polygonize needs a nonempty grid under 2^32 - 1 cells a side".into());
    }
    let bands: Vec<Band> = (0..count)
        .into_par_iter()
        .map(|b| {
            let r = rows(b);
            trace_band(width, height, r.start, r.end, source, budget)
        })
        .collect::<Result<_, String>>()?;
    let (next, labels, saddle, corners) = resolve(&bands)?;
    let mut stats: BTreeMap<i32, LabelStats> = BTreeMap::new();
    for band in &bands {
        for &(label, s) in &band.stats {
            let entry = stats.entry(label).or_default();
            entry.cells += s.cells;
            entry.edge_contaminated |= s.edge_contaminated;
        }
    }
    drop(bands);
    let rings = cycles(&next, &labels, &saddle, &corners);
    let mut by_label: BTreeMap<i32, Vec<Cycle>> = BTreeMap::new();
    for (label, ring, pinched) in rings {
        by_label.entry(label).or_default().push((ring, pinched));
    }
    if by_label.len() != stats.len() || by_label.keys().zip(stats.keys()).any(|(a, b)| a != b) {
        return Err("internal error: traced labels differ from counted labels".into());
    }
    let labelled: Vec<(i32, Vec<Cycle>, LabelStats)> = by_label
        .into_iter()
        .map(|(label, rings)| (label, rings, stats[&label]))
        .collect();
    labelled
        .into_par_iter()
        .map(|(label, rings, stats)| {
            assemble(rings)
                .map(|polygons| Catchment {
                    label,
                    polygons,
                    stats,
                })
                .map_err(|error| format!("label {label}: {error}"))
        })
        .collect()
}

/// Traces vertex rows `r0..r1`.
fn trace_band(
    width: usize,
    height: usize,
    r0: usize,
    r1: usize,
    source: &dyn LabelRows,
    budget: Option<&GraphBudget>,
) -> Result<Band, String> {
    // Cell rows first..last: the row above the band and the band's own.
    let first = r0.saturating_sub(1);
    let last = r1.min(height);
    let rows = last - first;
    let mut cells = vec![BACKGROUND; rows * width];
    let mut edge = vec![false; rows * width];
    if rows > 0 {
        source.read(first, rows, r0.min(last) - first, &mut cells, &mut edge)?;
    }
    let row = |r: usize| -> Option<&[i32]> {
        (r >= first && r < last).then(|| &cells[(r - first) * width..(r - first + 1) * width])
    };

    // Statistics of the band's own cells (rows r0..last).
    let mut counts: HashMap<i32, LabelStats> = HashMap::new();
    let own = (r0.max(first) - first) * width;
    let mut run: Option<(i32, LabelStats)> = None;
    for (&label, &e) in cells[own..].iter().zip(&edge[own..]) {
        if label == BACKGROUND {
            continue;
        }
        match &mut run {
            Some((l, s)) if *l == label => {
                s.cells += 1;
                s.edge_contaminated |= e;
            }
            _ => {
                if let Some((l, s)) = run.take() {
                    let entry = counts.entry(l).or_default();
                    entry.cells += s.cells;
                    entry.edge_contaminated |= s.edge_contaminated;
                }
                run = Some((
                    label,
                    LabelStats {
                        cells: 1,
                        edge_contaminated: e,
                    },
                ));
            }
        }
    }
    if let Some((l, s)) = run {
        let entry = counts.entry(l).or_default();
        entry.cells += s.cells;
        entry.edge_contaminated |= s.edge_contaminated;
    }
    drop(edge);
    let mut stats: Vec<(i32, LabelStats)> = counts.into_iter().collect();
    stats.sort_unstable_by_key(|&(l, _)| l);

    // Corner buffers, successor resolution, ring assembly (including the
    // pinch map), and the vector writer all scale with boundary complexity.
    // Charge in small groups so parallel bands stop well before exhausting
    // the stage's memory. The final charge is reduced to the actual count.
    const CHUNK: usize = 256;
    const CORNER_BYTES: usize = 256;
    let mut charged = 0;
    let mut band = Band {
        corners: Vec::new(),
        labels: Vec::new(),
        saddle: Vec::new(),
        next: Vec::new(),
        top_s: HashMap::new(),
        bottom_n: HashMap::new(),
        stats,
    };
    // Open vertical runs by column: southward runs waiting for their end,
    // northward ends waiting for their start below.
    let mut open_s = vec![Link::None; width + 1];
    let mut open_n = vec![Link::None; width + 1];
    if r0 > 0
        && let Some(above) = row(r0 - 1)
    {
        for c in 0..=width {
            let west = if c > 0 { above[c - 1] } else { BACKGROUND };
            let east = if c < width { above[c] } else { BACKGROUND };
            if west != east {
                if east != BACKGROUND {
                    open_s[c] = Link::FromTopS(c as u32);
                }
                if west != BACKGROUND {
                    open_n[c] = Link::UpN(c as u32);
                }
            }
        }
    }
    let empty = vec![BACKGROUND; width];
    for r in r0..r1 {
        let top = if r > 0 {
            row(r - 1).unwrap_or(&empty)
        } else {
            &empty
        };
        let bottom = row(r).unwrap_or(&empty);
        // Horizontal runs: the open eastward start, the pending westward end.
        let mut open_e = Link::None;
        let mut pending_w = Link::None;
        for c in 0..=width {
            let (nw, sw) = if c > 0 {
                (top[c - 1], bottom[c - 1])
            } else {
                (BACKGROUND, BACKGROUND)
            };
            let (ne, se) = if c < width {
                (top[c], bottom[c])
            } else {
                (BACKGROUND, BACKGROUND)
            };
            if nw == ne && sw == se && nw == sw {
                continue;
            }
            // Corner passes at this vertex: (in, out, corner id).
            let mut passes: [(u8, u8, u32); 4] = [(0, 0, 0); 4];
            let mut n = 0;
            let quad = [nw, ne, sw, se];
            for (i, &label) in quad.iter().enumerate() {
                if label == BACKGROUND || quad[..i].contains(&label) {
                    continue;
                }
                let mask = (usize::from(nw == label) << 3)
                    | (usize::from(ne == label) << 2)
                    | (usize::from(sw == label) << 1)
                    | usize::from(se == label);
                let saddle = mask == 0b0110 || mask == 0b1001;
                for &(din, dout) in &PASSES[mask] {
                    if din == u8::MAX || din == dout {
                        continue;
                    }
                    let corners = band.corners.len();
                    if let Some(budget) = budget
                        && corners == charged
                    {
                        budget.charge(CHUNK * CORNER_BYTES)?;
                        charged += CHUNK;
                    }
                    let id = u32::try_from(corners)
                        .map_err(|_| "too many boundary corners in one band")?;
                    band.corners.push([c as u32, r as u32]);
                    band.labels.push(label);
                    band.saddle.push(saddle);
                    band.next.push(Link::None);
                    passes[n] = (din, dout, id);
                    n += 1;
                }
            }
            let passes = &passes[..n];
            // Westward runs: a start links to the end found to its left,
            // before this vertex's own end becomes pending.
            for &(_, dout, id) in passes {
                if dout == W {
                    band.link(
                        Link::Corner(id),
                        std::mem::replace(&mut pending_w, Link::None),
                    )?;
                }
            }
            for &(din, _, id) in passes {
                if din == W {
                    pending_w = Link::Corner(id);
                }
            }
            // Northward runs, likewise by column.
            for &(_, dout, id) in passes {
                if dout == N {
                    band.link(
                        Link::Corner(id),
                        std::mem::replace(&mut open_n[c], Link::None),
                    )?;
                }
            }
            for &(din, _, id) in passes {
                if din == N {
                    open_n[c] = Link::Corner(id);
                }
            }
            // Eastward and southward runs end before new ones start.
            for &(din, _, id) in passes {
                if din == E {
                    band.link(std::mem::replace(&mut open_e, Link::None), Link::Corner(id))?;
                }
                if din == S {
                    band.link(
                        std::mem::replace(&mut open_s[c], Link::None),
                        Link::Corner(id),
                    )?;
                }
            }
            for &(_, dout, id) in passes {
                if dout == E {
                    open_e = Link::Corner(id);
                }
                if dout == S {
                    open_s[c] = Link::Corner(id);
                }
            }
        }
        if open_e != Link::None || pending_w != Link::None {
            return Err(format!(
                "internal error: unclosed horizontal run on vertex row {r}"
            ));
        }
    }
    for c in 0..=width {
        match open_s[c] {
            Link::None => {}
            from => band.link(from, Link::DownS(c as u32))?,
        }
        match open_n[c] {
            Link::None => {}
            to => {
                band.bottom_n.insert(c as u32, to);
            }
        }
    }
    if let Some(budget) = budget {
        budget
            .used
            .fetch_sub((charged - band.corners.len()) * CORNER_BYTES, Relaxed);
        budget.charge(96 * (band.top_s.len() + band.bottom_n.len() + band.stats.len()))?;
    }
    Ok(band)
}

impl Band {
    fn link(&mut self, from: Link, to: Link) -> Result<(), String> {
        match (from, to) {
            (Link::Corner(i), to) if to != Link::None => self.next[i as usize] = to,
            (Link::FromTopS(c), to) if to != Link::None => {
                self.top_s.insert(c, to);
            }
            _ => return Err("internal error: a boundary run has no end".into()),
        }
        Ok(())
    }
}

type Resolved = (Vec<u32>, Vec<i32>, Vec<bool>, Vec<[u32; 2]>);

/// Global successors of every corner, with labels, saddle flags and vertices.
fn resolve(bands: &[Band]) -> Result<Resolved, String> {
    let mut offsets = Vec::with_capacity(bands.len());
    let mut total = 0usize;
    for band in bands {
        offsets.push(total);
        total += band.corners.len();
    }
    if total >= u32::MAX as usize {
        return Err("too many boundary corners".into());
    }
    let parts: Vec<Vec<u32>> = bands
        .par_iter()
        .enumerate()
        .map(|(k, band)| {
            band.next
                .iter()
                .map(|&link| {
                    let (mut k, mut link) = (k, link);
                    loop {
                        link = match link {
                            Link::Corner(j) => return Ok((offsets[k] + j as usize) as u32),
                            Link::DownS(c) => {
                                k += 1;
                                bands.get(k).and_then(|b| b.top_s.get(&c)).copied()
                            }
                            Link::UpN(c) => {
                                k = k
                                    .checked_sub(1)
                                    .ok_or("internal error: a run leaves the top")?;
                                bands[k].bottom_n.get(&c).copied()
                            }
                            Link::None | Link::FromTopS(_) => None,
                        }
                        .ok_or("internal error: unmatched seam link")?;
                    }
                })
                .collect::<Result<Vec<u32>, String>>()
        })
        .collect::<Result<_, String>>()?;
    let mut labels = Vec::with_capacity(total);
    let mut saddle = Vec::with_capacity(total);
    let mut corners = Vec::with_capacity(total);
    for band in bands {
        labels.extend_from_slice(&band.labels);
        saddle.extend_from_slice(&band.saddle);
        corners.extend_from_slice(&band.corners);
    }
    Ok((parts.concat(), labels, saddle, corners))
}

/// The cycles of the successor permutation: label, vertices, and whether a
/// saddle corner (a possible pinch) is on it.
fn cycles(
    next: &[u32],
    labels: &[i32],
    saddle: &[bool],
    corners: &[[u32; 2]],
) -> Vec<(i32, Vec<[u32; 2]>, bool)> {
    let mut seen = vec![false; next.len()];
    let mut out = Vec::new();
    for start in 0..next.len() {
        if seen[start] {
            continue;
        }
        let mut ring = Vec::new();
        let mut pinched = false;
        let mut i = start;
        while !seen[i] {
            seen[i] = true;
            ring.push(corners[i]);
            pinched |= saddle[i];
            i = next[i] as usize;
        }
        debug_assert_eq!(i, start);
        out.push((labels[start], ring, pinched));
    }
    out
}

/// Splits a cycle at each vertex it visits twice into simple rings.
fn split_simple_rings(ring: Vec<[u32; 2]>, out: &mut Vec<Vec<[u32; 2]>>) {
    let mut stack: Vec<[u32; 2]> = Vec::with_capacity(ring.len());
    let mut at: HashMap<[u32; 2], usize> = HashMap::new();
    for v in ring {
        if let Some(&i) = at.get(&v) {
            let sub = stack.split_off(i);
            for u in &sub {
                at.remove(u);
            }
            out.push(sub);
        }
        at.insert(v, stack.len());
        stack.push(v);
    }
    out.push(stack);
}

/// Twice the signed area in grid coordinates (rows down): negative for an
/// exterior ring (counterclockwise on a north-up map), positive for a hole.
fn area2(ring: &[[u32; 2]]) -> i128 {
    let n = ring.len();
    let mut sum = 0i128;
    for i in 0..n {
        let [x1, y1] = ring[i];
        let [x2, y2] = ring[(i + 1) % n];
        sum += i128::from(x1) * i128::from(y2) - i128::from(x2) * i128::from(y1);
    }
    sum
}

/// Whether the doubled point `(px, py)` (odd coordinates, never on an edge)
/// is inside an orthogonal ring, by counting vertical edges to its right.
fn contains(ring: &[[u32; 2]], px: i64, py: i64) -> bool {
    let n = ring.len();
    let mut inside = false;
    for i in 0..n {
        let [x1, y1] = ring[i];
        let [x2, y2] = ring[(i + 1) % n];
        if x1 != x2 {
            continue;
        }
        let x = 2 * i64::from(x1);
        let (lo, hi) = (2 * i64::from(y1.min(y2)), 2 * i64::from(y1.max(y2)));
        if x > px && lo < py && py < hi {
            inside = !inside;
        }
    }
    inside
}

/// Builds the polygons of one label from its cycles.
fn assemble(cycles: Vec<Cycle>) -> Result<Vec<GridPolygon>, String> {
    let mut rings = Vec::with_capacity(cycles.len());
    for (ring, pinched) in cycles {
        if pinched {
            split_simple_rings(ring, &mut rings);
        } else {
            rings.push(ring);
        }
    }
    let mut shells: Vec<(i128, [u32; 4], Vec<[u32; 2]>)> = Vec::new();
    let mut holes: Vec<Vec<[u32; 2]>> = Vec::new();
    for ring in rings {
        let a = area2(&ring);
        if a < 0 {
            let mut bbox = [u32::MAX, u32::MAX, 0, 0];
            for &[x, y] in &ring {
                bbox = [
                    bbox[0].min(x),
                    bbox[1].min(y),
                    bbox[2].max(x),
                    bbox[3].max(y),
                ];
            }
            shells.push((-a, bbox, ring));
        } else if a > 0 {
            holes.push(ring);
        } else {
            return Err("internal error: a boundary ring has no area".into());
        }
    }
    if shells.is_empty() {
        return Err("internal error: no exterior ring".into());
    }
    // Innermost first: the first shell containing a hole is its parent.
    shells.sort_by_key(|s| s.0);
    let mut polygons: Vec<GridPolygon> = Vec::with_capacity(shells.len());
    let mut assigned: Vec<Vec<Vec<[u32; 2]>>> = vec![Vec::new(); shells.len()];
    for hole in holes {
        // An eastward edge has the label above it, so the cell below it lies
        // in the hole: its centre is inside exactly the hole's shell and the
        // shells enclosing that one.
        let n = hole.len();
        let [x, y] = (0..n)
            .find(|&i| hole[i][1] == hole[(i + 1) % n][1] && hole[(i + 1) % n][0] > hole[i][0])
            .map(|i| hole[i])
            .ok_or("internal error: a hole without an eastward edge")?;
        let (px, py) = (2 * i64::from(x) + 1, 2 * i64::from(y) + 1);
        let parent = shells
            .iter()
            .position(|(_, b, ring)| {
                i64::from(b[0]) * 2 < px
                    && px < i64::from(b[2]) * 2
                    && i64::from(b[1]) * 2 < py
                    && py < i64::from(b[3]) * 2
                    && contains(ring, px, py)
            })
            .ok_or("internal error: a hole outside every exterior ring")?;
        assigned[parent].push(hole);
    }
    for ((_, _, exterior), holes) in shells.into_iter().zip(assigned) {
        polygons.push(GridPolygon { exterior, holes });
    }
    Ok(polygons)
}

/// Grid corner `(column, row)` in map coordinates, added in GDAL's order.
#[inline]
pub fn corner_xy(gt: &[f64; 6], [c, r]: [u32; 2]) -> (f64, f64) {
    let (c, r) = (f64::from(c), f64::from(r));
    (
        (gt[0] + c * gt[1]) + r * gt[2],
        (gt[3] + c * gt[4]) + r * gt[5],
    )
}

/// The signed area of a closed ring as GEOS computes it (`Area::ofRingSigned`).
fn ring_area(points: &[(f64, f64)]) -> f64 {
    let n = points.len();
    if n < 3 {
        return 0.0;
    }
    let x0 = points[0].0;
    let mut sum = 0.0;
    for i in 1..n - 1 {
        let x = points[i].0 - x0;
        sum += x * (points[i - 1].1 - points[i + 1].1);
    }
    sum / 2.0
}

impl Catchment {
    /// The geometry as little-endian WKB (`Polygon` or `MultiPolygon`) in map
    /// coordinates, and its area as GEOS computes it from those coordinates.
    pub fn wkb(&self, gt: &[f64; 6]) -> (Vec<u8>, f64) {
        // Rings run with the label on their left, counterclockwise exteriors on a
        // north-up map; a south-up grid mirrors them.
        let flip = gt[1] * gt[5] - gt[2] * gt[4] > 0.0;
        let mut out = Vec::new();
        let mut area = 0.0;
        let multi = self.polygons.len() > 1;
        if multi {
            out.push(1);
            out.extend_from_slice(&6u32.to_le_bytes());
            out.extend_from_slice(&(self.polygons.len() as u32).to_le_bytes());
        }
        let mut points: Vec<(f64, f64)> = Vec::new();
        for polygon in &self.polygons {
            out.push(1);
            out.extend_from_slice(&3u32.to_le_bytes());
            out.extend_from_slice(&(1 + polygon.holes.len() as u32).to_le_bytes());
            let mut polygon_area = 0.0;
            for (k, ring) in std::iter::once(&polygon.exterior)
                .chain(&polygon.holes)
                .enumerate()
            {
                points.clear();
                points.extend(ring.iter().map(|&v| corner_xy(gt, v)));
                points.push(points[0]);
                if flip {
                    points.reverse();
                }
                out.extend_from_slice(&(points.len() as u32).to_le_bytes());
                for &(x, y) in &points {
                    out.extend_from_slice(&x.to_le_bytes());
                    out.extend_from_slice(&y.to_le_bytes());
                }
                let a = ring_area(&points).abs();
                polygon_area = if k == 0 { a } else { polygon_area - a };
            }
            area += polygon_area;
        }
        (out, area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(width: usize, cells: &[i32], band_rows: usize) -> Vec<Catchment> {
        let source = MemoryLabels {
            width,
            labels: cells,
            edge: &[],
        };
        polygonize(width, cells.len() / width, &source, band_rows).unwrap()
    }

    fn rings(c: &Catchment) -> Vec<(usize, usize)> {
        c.polygons
            .iter()
            .map(|p| (p.exterior.len(), p.holes.len()))
            .collect()
    }

    #[test]
    fn single_cell_is_a_square() {
        let out = run(1, &[5], 1);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].label, 5);
        assert_eq!(out[0].polygons[0].exterior.len(), 4);
        assert_eq!(area2(&out[0].polygons[0].exterior), -2);
    }

    #[test]
    fn diagonal_cells_stay_apart() {
        #[rustfmt::skip]
        let cells = [
            1, -1,
            -1, 1,
        ];
        let out = run(2, &cells, 1);
        assert_eq!(rings(&out[0]), vec![(4, 0), (4, 0)]);
    }

    #[test]
    fn hole_touching_exterior_is_split() {
        // The hole (0) of the 1s touches the outside at a corner.
        #[rustfmt::skip]
        let cells = [
            1, 1, 1,
            1, 0, 1,
            1, 1, -1,
        ];
        for band in 1..6 {
            let out = run(3, &cells, band);
            assert_eq!(rings(&out[1]), vec![(6, 1)], "band {band}");
            assert_eq!(rings(&out[0]), vec![(4, 0)], "band {band}");
        }
    }

    #[test]
    fn bullseye_nests_by_label() {
        #[rustfmt::skip]
        let cells = [
            1, 1, 1, 1, 1,
            1, 2, 2, 2, 1,
            1, 2, 1, 2, 1,
            1, 2, 2, 2, 1,
            1, 1, 1, 1, 1,
        ];
        for band in [1, 2, 3, 7] {
            let out = run(5, &cells, band);
            let mut one = rings(&out[0]);
            one.sort();
            assert_eq!(one, vec![(4, 0), (4, 1)]);
            assert_eq!(rings(&out[1]), vec![(4, 1)]);
            assert_eq!(out[0].stats.cells, 17);
            assert_eq!(out[1].stats.cells, 8);
        }
    }

    /// Polygons in a canonical form: each ring rotated to its least vertex,
    /// holes and polygons sorted.
    fn canonical(c: &Catchment) -> Vec<Vec<Vec<[u32; 2]>>> {
        let rotate = |r: &Vec<[u32; 2]>| {
            let k = (0..r.len()).min_by_key(|&i| r[i]).unwrap();
            let mut r = r.clone();
            r.rotate_left(k);
            r
        };
        let mut out: Vec<Vec<Vec<[u32; 2]>>> = c
            .polygons
            .iter()
            .map(|p| {
                let mut holes: Vec<_> = p.holes.iter().map(rotate).collect();
                holes.sort();
                std::iter::once(rotate(&p.exterior)).chain(holes).collect()
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn band_size_never_changes_the_result() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..60 {
            let width = 1 + (next() % 23) as usize;
            let height = 1 + (next() % 23) as usize;
            let labels = 1 + (next() % 4) as i32;
            let cells: Vec<i32> = (0..width * height)
                .map(|_| (next() % (labels as u64 + 1)) as i32 - 1)
                .collect();
            let reference = run(width, &cells, height + 1);
            let total: u64 = reference.iter().map(|c| c.stats.cells).sum();
            assert_eq!(total, cells.iter().filter(|&&l| l >= 0).count() as u64);
            for c in &reference {
                let area: i128 = c
                    .polygons
                    .iter()
                    .map(|p| -area2(&p.exterior) - p.holes.iter().map(|h| area2(h)).sum::<i128>())
                    .sum();
                assert_eq!(area, 2 * i128::from(c.stats.cells));
            }
            for band in [1, 2, 3, 5] {
                let banded = run(width, &cells, band);
                assert_eq!(banded.len(), reference.len());
                for (a, b) in reference.iter().zip(&banded) {
                    assert_eq!((a.label, a.stats), (b.label, b.stats));
                    assert_eq!(canonical(a), canonical(b), "band {band}");
                }
            }
        }
    }

    #[test]
    fn area_matches_cell_count() {
        let out = run(3, &[1, 1, 2, 1, 2, 2, 1, 1, 1], 2);
        let gt = [100.0, 10.0, 0.0, 200.0, 0.0, -10.0];
        for c in &out {
            let (_, area) = c.wkb(&gt);
            assert_eq!(area, c.stats.cells as f64 * 100.0);
        }
    }
}
