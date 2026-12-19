// SPDX-License-Identifier: GPL-3.0-only
//! Tile-local D-infinity facets and global Garbrecht–Martz levels.

use crate::d8_tiled::{TileOutput, check_level};
use crate::dinf::{self, ANGLE_NODATA, FLAT, Facets, crosses, flat_seeds, route_flat, steep_cell};
use crate::flat_level::{Heights, encode};
use crate::tiling::{
    BorderTable, HaloWindow, Result, Ring, StoreOptions, Tier, TileElement, TileId, TileSpec,
    TileStore, workers,
};
use crate::{FEL_NODATA, Grid, SCALAR_NODATA, profile};

pub(crate) const COMPRESSED: StoreOptions = StoreOptions {
    prefilter: None,
    initial: Tier::Compressed,
};

/// Budget for the simultaneously live perimeters and tile scheduling lists.
pub fn perimeter_bytes(spec: TileSpec) -> u64 {
    let (w, h) = spec.tile_size();
    spec.tile_count() as u64 * (40 * (w + h) as u64 + 1024)
}

/// All kernels address a core surrounded by one padded cell on each side.
pub(crate) struct Frame {
    pub(crate) halo: HaloWindow,
    pub(crate) grid: Grid,
}

impl Frame {
    pub(crate) fn new(spec: TileSpec, id: TileId) -> Result<Self> {
        let halo = spec.halo_window(id);
        let grid = Grid::new(halo.buffer_width(), halo.buffer_height()).ok_or_else(|| {
            crate::tiling::Error::Invalid("D-infinity halo exceeds tile index capacity".into())
        })?;
        Ok(Self { halo, grid })
    }

    pub(crate) fn core(&self) -> impl Iterator<Item = usize> + '_ {
        let stride = self.grid.width();
        (1..=self.halo.core.height)
            .flat_map(move |y| y * stride + 1..y * stride + 1 + self.halo.core.width)
    }

    pub(crate) fn perimeter(&self) -> impl Iterator<Item = usize> {
        let stride = self.grid.width();
        let (w, h) = (self.halo.core.width, self.halo.core.height);
        (stride + 1..stride + 1 + w)
            .chain((2..h).flat_map(move |y| {
                [y * stride + 1, y * stride + w]
                    .into_iter()
                    .take(if w == 1 { 1 } else { 2 })
            }))
            .chain((h * stride + 1..h * stride + 1 + w).take(if h == 1 { 0 } else { w }))
    }

    #[inline]
    pub(crate) fn owns(&self, i: usize) -> bool {
        self.grid.interior(i, i % self.grid.width())
    }

    pub(crate) fn row(&self, i: usize) -> usize {
        self.halo.core.y + i / self.grid.width() - 1
    }

    pub(crate) fn ring_cell<T: Copy>(&self, ring: &Ring<T>, i: usize) -> T {
        let stride = self.grid.width();
        let (x, y) = (i % stride, i / stride);
        if y == 0 {
            ring.north[x]
        } else if y == self.grid.height() - 1 {
            ring.south[x]
        } else if x == 0 {
            ring.west[y - 1]
        } else {
            debug_assert_eq!(x, stride - 1);
            ring.east[y - 1]
        }
    }

    pub(crate) fn expand<T: Copy>(&self, values: &[T], outside: T) -> Vec<T> {
        let stride = self.grid.width();
        let mut halo = vec![outside; self.grid.cells()];
        for (row, values) in values.chunks_exact(self.halo.core.width).enumerate() {
            let start = (row + 1) * stride + 1;
            halo[start..start + values.len()].copy_from_slice(values);
        }
        halo
    }

    pub(crate) fn load<T: TileElement>(
        &self,
        id: TileId,
        store: &TileStore<T>,
        borders: &BorderTable<T>,
        outside: T,
    ) -> Result<Vec<T>> {
        let mut values = Vec::new();
        store.get_into(id, &mut values)?;
        let mut halo = self.expand(&values, outside);
        borders.fill_halo_ring(id, &self.halo, &mut halo, outside)?;
        Ok(halo)
    }
}

pub(crate) fn schedule_neighbors(spec: TileSpec, pending: &mut [bool], id: TileId) {
    for k in 1..9 {
        if let Some(other) = spec.neighbor(id, k) {
            pending[spec.index(other)] = true;
        }
    }
}

/// A level-ordered BFS with arbitrary initial levels from the tile ring.
/// Existing labels are upper bounds, so only lowered cells are enqueued.
fn bfs(
    frame: &Frame,
    angle: &[f32],
    values: &mut [u32],
    seeds: &mut [(u32, u32)],
    can_step: impl Fn(usize, usize, usize) -> bool,
) {
    seeds.sort_unstable_by_key(|seed| seed.0);
    let mut seeds = seeds.iter().copied().peekable();
    let mut current = Vec::new();
    let mut next = Vec::new();
    let mut level = 0;
    let stride = frame.grid.width();
    while !current.is_empty() || seeds.peek().is_some() {
        if current.is_empty() {
            level = seeds.peek().unwrap().0;
        }
        while seeds.peek().is_some_and(|s| s.0 == level) {
            current.push(seeds.next().unwrap().1);
        }
        let lower = level + 1;
        for i in current.drain(..).map(|i| i as usize) {
            if values[i] != level {
                continue;
            }
            let col = i % stride;
            let inside = i >= 2 * stride
                && i < frame.grid.cells() - 2 * stride
                && col > 1
                && col + 2 < stride;
            for k in 1..9 {
                let j = frame.grid.offset(i, k);
                if (inside || frame.owns(j))
                    && angle[j] == FLAT
                    && (values[j] == 0 || values[j] > lower)
                    && can_step(i, j, k)
                {
                    values[j] = lower;
                    next.push(j as u32);
                }
            }
        }
        std::mem::swap(&mut current, &mut next);
        level = lower;
    }
}

struct Levels {
    store: TileStore<u32>,
    borders: BorderTable<u32>,
}

impl Levels {
    fn new(spec: TileSpec, surface: &TileStore<f32>, name: &str) -> Self {
        Self {
            store: surface.cache().store(name, COMPRESSED),
            borders: BorderTable::new(spec, 0),
        }
    }

    fn save(&self, id: TileId, frame: &Frame, values: &[u32]) -> Result<(u32, bool)> {
        let mut changed = false;
        self.borders.update(id, |border| {
            let stride = frame.grid.width();
            for i in frame.perimeter() {
                let (x, y) = (i % stride - 1, i / stride - 1);
                if border.get(x, y) != Some(values[i]) {
                    border.set(x, y, values[i]);
                    changed = true;
                }
            }
        });
        let core: Vec<_> = frame.core().map(|i| values[i]).collect();
        let max = core.iter().copied().max().unwrap_or(0);
        self.store.put_owned(id, core)?;
        Ok((max, changed))
    }
}

struct FlatPass<'a> {
    spec: TileSpec,
    surface: &'a TileStore<f32>,
    heights: &'a BorderTable<f32>,
    /// What `surface` and `heights` hold in this pass.
    units: Heights,
    angles: &'a TileStore<f32>,
    directions: &'a BorderTable<f32>,
    fall: Levels,
    rise: Levels,
}

impl FlatPass<'_> {
    fn can_lower_perimeter(&self, id: TileId, frame: &Frame) -> bool {
        let ring_a = self.directions.ring(id, ANGLE_NODATA);
        let ring_z = self.heights.ring(id, FEL_NODATA);
        let ring_f = self.fall.borders.ring(id, 0);
        let ring_r = self.rise.borders.ring(id, 0);
        let angle = self.directions.read(id);
        let height = self.heights.read(id);
        let fall = self.fall.borders.read(id);
        let rise = self.rise.borders.read(id);
        let grid = frame.grid;
        let stride = grid.width();
        frame.perimeter().any(|i| {
            let (x, y) = (i % stride - 1, i / stride - 1);
            if angle.get(x, y) != Some(FLAT) {
                return false;
            }
            let z = height.get(x, y).unwrap();
            let f = fall.get(x, y).unwrap();
            let r = rise.get(x, y).unwrap();
            (1..9).any(|k| {
                let j = grid.offset(i, k);
                if frame.owns(j) || frame.ring_cell(&ring_a, j) != FLAT {
                    return false;
                }
                let near_r = frame.ring_cell(&ring_r, j);
                let near_f = frame.ring_cell(&ring_f, j);
                // Screening may admit a blocked diagonal. The full halo
                // crossing check runs before any level is lowered.
                (near_r != 0 && (r == 0 || near_r + 1 < r))
                    || (near_f != 0
                        && (f == 0 || near_f + 1 < f)
                        && frame.ring_cell(&ring_z, j) == z)
            })
        })
    }

    fn visit(&self, id: TileId, initialize: bool) -> Result<Option<(u32, u32, bool)>> {
        let frame = Frame::new(self.spec, id)?;
        if !initialize && !self.can_lower_perimeter(id, &frame) {
            return Ok(None);
        }
        let angle = frame.load(id, self.angles, self.directions, ANGLE_NODATA)?;
        let z = frame.load(id, self.surface, self.heights, FEL_NODATA)?;
        let grid = frame.grid;
        let allowed = |i, j, k| z[i] == z[j] && !crosses(grid, &angle, i, k);
        let mut fall_seeds = Vec::new();
        let mut rise_seeds = Vec::new();
        let (mut f, mut r) = if initialize {
            let mut f = vec![0; grid.cells()];
            let mut r = vec![0; grid.cells()];
            for i in frame.core().filter(|&i| angle[i] == FLAT) {
                (f[i], r[i]) = flat_seeds(grid, &z, self.units, &angle, i);
                if f[i] > 0 {
                    fall_seeds.push((f[i], i as u32));
                }
                if r[i] > 0 {
                    rise_seeds.push((r[i], i as u32));
                }
            }
            (f, r)
        } else {
            let mut f = frame.load(id, &self.fall.store, &self.fall.borders, 0)?;
            let mut r = frame.load(id, &self.rise.store, &self.rise.borders, 0)?;
            for i in frame.perimeter().filter(|&i| angle[i] == FLAT) {
                for k in 1..9 {
                    let j = grid.offset(i, k);
                    if frame.owns(j) || angle[j] != FLAT {
                        continue;
                    }
                    let opposite = usize::from(crate::OPPOSITE[k]);
                    if f[j] != 0 && (f[i] == 0 || f[j] + 1 < f[i]) && allowed(j, i, opposite) {
                        f[i] = f[j] + 1;
                        fall_seeds.push((f[i], i as u32));
                    }
                    if r[j] != 0 && (r[i] == 0 || r[j] + 1 < r[i]) {
                        r[i] = r[j] + 1;
                        rise_seeds.push((r[i], i as u32));
                    }
                }
            }
            if fall_seeds.is_empty() && rise_seeds.is_empty() {
                return Ok(None);
            }
            (f, r)
        };
        bfs(&frame, &angle, &mut f, &mut fall_seeds, allowed);
        drop(fall_seeds);
        bfs(&frame, &angle, &mut r, &mut rise_seeds, |_, _, _| true);
        let (max_f, change_f) = self.fall.save(id, &frame, &f)?;
        let (max_r, change_r) = self.rise.save(id, &frame, &r)?;
        Ok(Some((max_f, max_r, change_f || change_r)))
    }

    fn route(
        &self,
        id: TileId,
        last: (u32, u32),
        geometry: &[Facets],
        next_heights: &BorderTable<f32>,
    ) -> Result<u64> {
        let frame = Frame::new(self.spec, id)?;
        let z = frame.load(id, self.surface, self.heights, FEL_NODATA)?;
        let f = frame.load(id, &self.fall.store, &self.fall.borders, 0)?;
        let r = frame.load(id, &self.rise.store, &self.rise.borders, 0)?;
        let mut a = Vec::new();
        self.angles.get_into(id, &mut a)?;
        let stalled = last.0.max(1) + 2;
        let mut remaining = 0;
        let mut next = vec![encode(1); a.len()];
        for ((angle, elevation), i) in a.iter_mut().zip(&mut next).zip(frame.core()) {
            if *angle != FLAT {
                continue;
            }
            let row = if geometry.len() == 1 { 0 } else { frame.row(i) };
            // Neighbors with zero fall and zero rise include nonflat cells.
            // A stalled flat with a positive rise remains in this pass's dn.
            let surface = |j| {
                let undrained = f[j] == 0 && (j == i || r[j] > 0);
                let fall = if undrained { stalled } else { f[j] };
                dinf::surface(fall, r[j], last.1)
            };
            *angle = route_flat(frame.grid, i, &z, self.units, &r, surface, &geometry[row])
                .unwrap_or(if f[i] == 0 { ANGLE_NODATA } else { FLAT });
            *elevation = encode(surface(i));
            remaining += u64::from(*angle == FLAT);
        }
        self.directions.set_from_tile(id, &a)?;
        self.angles.put_owned(id, a)?;
        next_heights.set_from_tile(id, &next)?;
        if remaining > 0 {
            self.surface.put_owned(id, next)?;
        } else {
            self.surface.remove(id);
        }
        Ok(remaining)
    }
}

/// Consumes the filled tiles (using their store for the next flat surface)
/// and returns the angle tiles and their one-cell perimeters.
pub fn dinf_flow_tiled(
    spec: TileSpec,
    threads: usize,
    spacing: &[(f64, f64)],
    nodata: f32,
    surface: TileStore<f32>,
    mut heights: BorderTable<f32>,
    slope_output: Option<&TileOutput<'_, f32>>,
) -> Result<(TileStore<f32>, BorderTable<f32>)> {
    let geometry: Vec<_> = spacing.iter().copied().map(Facets::new).collect();
    let angles = surface.cache().store("dinf.angle", COMPRESSED);
    let directions = BorderTable::new(spec, ANGLE_NODATA);
    let steep = profile::span("dinf.tiled.steep");
    let counts = workers::map(threads, spec.tile_count(), |t| {
        let id = spec.id_at(t);
        let frame = Frame::new(spec, id)?;
        let z = frame.load(id, &surface, &heights, nodata)?;
        let mut a = Vec::with_capacity(frame.halo.core.cells());
        let mut s = slope_output.map(|_| Vec::with_capacity(a.capacity()));
        let rect = frame.halo.core;
        for y in 0..rect.height {
            let row = y + rect.y;
            let facet = &geometry[if geometry.len() == 1 { 0 } else { row }];
            for x in 0..rect.width {
                let i = (y + 1) * frame.grid.width() + x + 1;
                let col = x + rect.x;
                let (angle, slope) = if row == 0
                    || row + 1 == spec.raster_height()
                    || col == 0
                    || col + 1 == spec.raster_width()
                {
                    (ANGLE_NODATA, SCALAR_NODATA)
                } else {
                    steep_cell(frame.grid, &z, nodata, i, facet)
                };
                a.push(angle);
                if let Some(slopes) = &mut s {
                    slopes.push(slope);
                }
            }
        }
        if let (Some(output), Some(slopes)) = (slope_output, s) {
            output(id, &slopes)?;
        }
        directions.set_from_tile(id, &a)?;
        let flats = a.iter().filter(|&&a| a == FLAT).count() as u64;
        angles.put_owned(id, a)?;
        if flats == 0 {
            surface.remove(id);
        }
        Ok(flats)
    })?;
    drop(steep);
    let _flats = profile::span("dinf.tiled.flats");
    let mut remaining: u64 = counts.iter().sum();
    profile::count("dinf.initial_flats", remaining);
    let mut active: Vec<_> = (0..spec.tile_count()).filter(|&t| counts[t] > 0).collect();
    let mut passes = 0;
    let mut rounds = 0;
    let mut units = Heights::Elevations;
    while remaining > 0 {
        passes += 1;
        let pass = FlatPass {
            spec,
            surface: &surface,
            heights: &heights,
            units,
            angles: &angles,
            directions: &directions,
            fall: Levels::new(spec, &surface, "dinf.fall"),
            rise: Levels::new(spec, &surface, "dinf.rise"),
        };
        let mut maxima = vec![(0, 0); spec.tile_count()];
        let mut work = active.clone();
        let mut initialize = true;
        while !work.is_empty() {
            rounds += 1;
            let updates = workers::map(threads, work.len(), |i| {
                pass.visit(spec.id_at(work[i]), initialize)
            })?;
            let mut pending = vec![false; spec.tile_count()];
            for (&t, update) in work.iter().zip(updates) {
                if let Some((max_fall, max_rise, changed)) = update {
                    maxima[t] = (max_fall, max_rise);
                    if changed {
                        schedule_neighbors(spec, &mut pending, spec.id_at(t));
                    }
                }
            }
            work = active.iter().copied().filter(|&t| pending[t]).collect();
            initialize = false;
        }
        let last = active
            .iter()
            .map(|&t| maxima[t])
            .fold((0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1)));
        check_level(passes as usize, last.0, last.1)?;
        let next_heights = BorderTable::new(spec, encode(1));
        let counts = workers::map(threads, active.len(), |i| {
            pass.route(spec.id_at(active[i]), last, &geometry, &next_heights)
        })?;
        let next: u64 = counts.iter().sum();
        if next == remaining {
            break;
        }
        remaining = next;
        active = active
            .into_iter()
            .zip(counts)
            .filter_map(|(t, n)| (n > 0).then_some(t))
            .collect();
        heights = next_heights;
        units = Heights::Levels;
    }
    profile::count("dinf.tiled.flat_passes", passes);
    profile::count("dinf.tiled.flat_rounds", rounds);
    Ok((angles, directions))
}
