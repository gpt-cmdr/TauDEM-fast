// SPDX-License-Identifier: GPL-3.0-only
//! Bounded-memory topological traversal of the fractional receiver graph.
//!
//! Each tile drains its ready cells, publishes finalized perimeter samples and
//! wakes adjoining tiles. A tile can be revisited if different flow paths
//! cross its boundary. Each cell is evaluated once, in TauDEM neighbor order,
//! even if the dependency graph of the tiles themselves contains cycles.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::areadinf::{Fractions, Total, no_total};
use crate::dinf_tiled::{COMPRESSED, Frame, schedule_neighbors};
use crate::geodesic::specific_area;
use crate::tiling::{
    BorderTable, Error, Result, TileElement, TileId, TileSpec, TileStore, workers,
};
use crate::{FlowCycle, OPPOSITE, SCALAR_NODATA, missing, profile};

const COUNT: u16 = 15;
const EXTERNAL: u16 = 16;
const DONE: u16 = 64;
const EDGE: u16 = 128;
const INACTIVE: u16 = u16::MAX;

fn receives(source: u16, direction: usize) -> bool {
    source != INACTIVE && source & (1 << (direction + 7)) != 0
}

#[inline]
fn inbound(k: usize) -> usize {
    usize::from(OPPOSITE[k])
}

fn external_ready(frame: &Frame, state: &[u16], i: usize) -> bool {
    waiting_sources(frame, state, i) == 0
}

fn waiting_sources(frame: &Frame, state: &[u16], i: usize) -> u8 {
    let mut mask = 0;
    for k in 1..9 {
        let j = frame.grid.offset(i, k);
        if !frame.owns(j) && receives(state[j], inbound(k)) && state[j] & DONE == 0 {
            mask |= 1 << (k - 1);
        }
    }
    mask
}

struct Solve<'a, T: Total + TileElement> {
    spec: TileSpec,
    angles: &'a TileStore<f32>,
    directions: &'a BorderTable<f32>,
    spacing: Vec<Fractions>,
    nodata: f32,
    weights: Option<&'a TileStore<f32>>,
    /// Cell width and height per row, to accumulate cell areas.
    cells: Option<&'a [(f64, f64)]>,
    area: TileStore<T>,
    state: TileStore<u16>,
    border: BorderTable<T::Packed>,
    waiting: BorderTable<u8>,
    /// Cells with an angle.
    active: AtomicU64,
}

impl<T: Total + TileElement> Solve<'_, T> {
    fn visit(&self, id: TileId, initialize: bool) -> Result<(usize, bool)> {
        let frame = Frame::new(self.spec, id)?;
        let grid = frame.grid;
        let stride = grid.width();
        if !initialize {
            // Check the perimeter before touching the tile's spillable layers.
            let ring = self.border.ring(id, T::Packed::default());
            let waiting = self.waiting.read(id);
            if !frame.perimeter().any(|i| {
                let mask = waiting.get(i % stride - 1, i / stride - 1).unwrap();
                mask != 0
                    && (1..9).all(|k| {
                        mask & (1 << (k - 1)) == 0
                            || frame.ring_cell(&ring, grid.offset(i, k)) != T::Packed::default()
                    })
            }) {
                return Ok((0, false));
            }
        }
        let params = |i| {
            &self.spacing[if self.spacing.len() == 1 {
                0
            } else {
                frame.row(i)
            }]
        };
        let angle = frame.load(id, self.angles, self.directions, self.nodata)?;
        let mut core_state = Vec::new();
        let mut core_area = Vec::new();
        let nodata = T::round(f64::from(SCALAR_NODATA));
        let (mut state, mut area) = if initialize {
            (vec![INACTIVE; grid.cells()], vec![nodata; grid.cells()])
        } else {
            self.state.get_into(id, &mut core_state)?;
            self.area.get_into(id, &mut core_area)?;
            (
                frame.expand(&core_state, INACTIVE),
                frame.expand(&core_area, nodata),
            )
        };
        let mut border = vec![T::Packed::default(); grid.cells()];
        self.border
            .fill_halo_ring(id, &frame.halo, &mut border, T::Packed::default())?;
        for (i, (&a, s)) in angle.iter().zip(&mut state).enumerate() {
            if !missing(a, self.nodata) && (initialize || !frame.owns(i)) {
                let directions = u16::from(params(i).directions(a)) << 8;
                let (total, done) = T::unpack(border[i]);
                *s = directions | done;
                if *s & DONE != 0 {
                    area[i] = total;
                }
            }
        }
        let mut queue = VecDeque::new();
        if initialize {
            let mut active = 0;
            for i in frame.core() {
                if state[i] == INACTIVE {
                    continue;
                }
                active += 1;
                for k in 1..9 {
                    let j = grid.offset(i, k);
                    if state[j] == INACTIVE {
                        state[i] |= EDGE;
                    } else if receives(state[j], inbound(k)) {
                        if frame.owns(j) {
                            state[i] += 1;
                        } else {
                            state[i] |= EXTERNAL;
                        }
                    }
                }
                if state[i] & (COUNT | EXTERNAL) == 0 {
                    queue.push_back(i as u32);
                }
            }
            self.active.fetch_add(active, Relaxed);
        }
        for i in frame.perimeter() {
            if state[i] & (EXTERNAL | COUNT | DONE) == EXTERNAL && external_ready(&frame, &state, i)
            {
                state[i] &= !EXTERNAL;
                queue.push_back(i as u32);
            }
        }

        let weights = if queue.is_empty() {
            None
        } else {
            self.weights
                .map(|weights| {
                    let mut values = Vec::new();
                    weights.get_into(id, &mut values)?;
                    Ok::<_, crate::tiling::Error>(frame.expand(&values, 0.0))
                })
                .transpose()?
        };
        let mut settled = 0;
        let mut changed = false;
        while let Some(i) = queue.pop_front().map(|i| i as usize) {
            settled += 1;
            let mut sum = T::round(0.0);
            let mut edge = state[i] & EDGE;
            for k in 1..9 {
                let j = grid.offset(i, k);
                let from = inbound(k);
                if receives(state[j], from) {
                    let upstream: f64 = area[j].into();
                    if no_total(upstream) {
                        edge = EDGE;
                    } else {
                        edge |= state[j] & EDGE;
                        let p = params(j).proportion(angle[j], from);
                        sum = T::round(sum.into() + p * upstream);
                    }
                }
            }
            let own = match (&weights, self.cells) {
                (Some(w), _) => f64::from(w[i]),
                (None, Some(cells)) => {
                    let (dx, dy) = cells[frame.row(i)];
                    dx * dy
                }
                (None, None) => params(i).width,
            };
            area[i] = T::round(sum.into() + own);
            state[i] |= DONE | edge;

            let mut routes = state[i] >> 8;
            while routes != 0 {
                let k = routes.trailing_zeros() as usize + 1;
                routes &= routes - 1;
                let j = grid.offset(i, k);
                if state[j] == INACTIVE {
                    continue;
                }
                if frame.owns(j) {
                    state[j] -= 1;
                    if state[j] & COUNT == 0
                        && (state[j] & EXTERNAL == 0 || external_ready(&frame, &state, j))
                    {
                        queue.push_back(j as u32);
                    }
                } else {
                    changed = true;
                    border[i] = area[i].pack(DONE | edge);
                }
            }
        }

        if changed {
            self.border.update(id, |out| {
                let stride = grid.width();
                for i in frame
                    .perimeter()
                    .filter(|&i| border[i] != T::Packed::default())
                {
                    out.set(i % stride - 1, i / stride - 1, border[i]);
                }
            });
        }
        if initialize || settled != 0 {
            self.waiting.update(id, |wait| {
                for i in frame.perimeter() {
                    let mask = if state[i] & (EXTERNAL | COUNT | DONE) == EXTERNAL {
                        waiting_sources(&frame, &state, i)
                    } else {
                        0
                    };
                    wait.set(i % stride - 1, i / stride - 1, mask);
                }
            });
            core_state.clear();
            core_state.extend(frame.core().map(|i| state[i]));
            core_area.clear();
            core_area.extend(frame.core().map(|i| area[i]));
            self.state.put_owned(id, core_state)?;
            self.area.put_owned(id, core_area)?;
        }
        Ok((settled, changed))
    }

    /// The cells no visit could settle: those on or downstream of a cycle.
    fn cycle(&self) -> Result<FlowCycle> {
        let mut cells = 0;
        let mut first = None;
        let mut state = Vec::new();
        for id in self.spec.row_major() {
            self.state.get_into(id, &mut state)?;
            let rect = self.spec.rect(id);
            for (i, &s) in state.iter().enumerate() {
                if s != INACTIVE && s & DONE == 0 {
                    cells += 1;
                    let at = (rect.y + i / rect.width, rect.x + i % rect.width);
                    first = Some(first.map_or(at, |f| at.min(f)));
                }
            }
        }
        let (row, column) = first.unwrap_or_default();
        Ok(FlowCycle::Dinf {
            cells,
            first: (column, row),
        })
    }
}

fn missing_tile(id: TileId) -> Error {
    Error::Invalid(format!("missing D-infinity area tile {id:?}"))
}

pub struct TiledDinfArea {
    area: TileStore<f32>,
    state: TileStore<u16>,
}

impl TiledDinfArea {
    /// Takes a completed tile and forms the checked samples by masking it.
    pub fn take(&self, id: TileId) -> Result<(Vec<f32>, Vec<f32>)> {
        let values = self.area.take(id)?.ok_or_else(|| missing_tile(id))?;
        mask(values, &self.state, id)
    }
}

/// The unchecked samples of a tile and the same with nodata on edge cells.
fn mask(values: Vec<f32>, state: &TileStore<u16>, id: TileId) -> Result<(Vec<f32>, Vec<f32>)> {
    let state = state.take(id)?.ok_or_else(|| missing_tile(id))?;
    let checked = values
        .iter()
        .zip(state)
        .map(|(&v, s)| if s & EDGE != 0 { SCALAR_NODATA } else { v })
        .collect();
    Ok((values, checked))
}

/// Contributing areas in square metres from [`area_dinf_tiled_geodesic`].
pub struct TiledGeodesicArea<'a> {
    spec: TileSpec,
    angles: &'a TileStore<f32>,
    cells: &'a [(f64, f64)],
    area: TileStore<f64>,
    state: TileStore<u16>,
}

impl TiledGeodesicArea<'_> {
    /// Takes a completed tile, with its angles, as specific catchment area:
    /// the unchecked and the checked samples.
    pub fn take(&self, id: TileId) -> Result<(Vec<f32>, Vec<f32>)> {
        let area = self.area.take(id)?.ok_or_else(|| missing_tile(id))?;
        let angles = self.angles.take(id)?.ok_or_else(|| missing_tile(id))?;
        let rect = self.spec.rect(id);
        let values = area
            .into_iter()
            .zip(angles)
            .enumerate()
            .map(|(i, (area, angle))| {
                if no_total(area) {
                    SCALAR_NODATA
                } else {
                    specific_area(area, angle, self.cells[rect.y + i / rect.width])
                }
            })
            .collect();
        mask(values, &self.state, id)
    }
}

/// Tiled AreaDinf. Angles that contain a flow cycle are an error, as in
/// [`crate::try_area_dinf`].
pub fn area_dinf_tiled(
    spec: TileSpec,
    threads: usize,
    spacing: &[(f64, f64)],
    angles: &TileStore<f32>,
    directions: &BorderTable<f32>,
    nodata: f32,
    weights: Option<&TileStore<f32>>,
) -> Result<TiledDinfArea> {
    let (area, state) = totals(
        spec, threads, spacing, angles, directions, nodata, weights, None,
    )?;
    Ok(TiledDinfArea { area, state })
}

/// Tiled [`crate::try_area_dinf_geodesic`], with the same result.
pub fn area_dinf_tiled_geodesic<'a>(
    spec: TileSpec,
    threads: usize,
    spacing: &[(f64, f64)],
    cells: &'a [(f64, f64)],
    angles: &'a TileStore<f32>,
    directions: &BorderTable<f32>,
    nodata: f32,
) -> Result<TiledGeodesicArea<'a>> {
    assert_eq!(cells.len(), spec.raster_height());
    let (area, state) = totals(
        spec,
        threads,
        spacing,
        angles,
        directions,
        nodata,
        None,
        Some(cells),
    )?;
    Ok(TiledGeodesicArea {
        spec,
        angles,
        cells,
        area,
        state,
    })
}

/// Bytes [`area_dinf_tiled_geodesic`] needs beyond [`area_dinf_tiled`]: wider
/// perimeter values, and Float64 areas in each worker's tile buffers.
pub fn geodesic_bytes(spec: TileSpec, threads: usize) -> u64 {
    let (w, h) = spec.tile_size();
    spec.tile_count() as u64 * 16 * (w + h) as u64
        + threads as u64 * 16 * ((w + 2) * (h + 2)) as u64
}

#[allow(clippy::too_many_arguments)]
fn totals<T: Total + TileElement>(
    spec: TileSpec,
    threads: usize,
    spacing: &[(f64, f64)],
    angles: &TileStore<f32>,
    directions: &BorderTable<f32>,
    nodata: f32,
    weights: Option<&TileStore<f32>>,
    cells: Option<&[(f64, f64)]>,
) -> Result<(TileStore<T>, TileStore<u16>)> {
    let cache = angles.cache();
    let solve = Solve::<T> {
        spec,
        angles,
        directions,
        spacing: spacing.iter().copied().map(Fractions::new).collect(),
        nodata,
        weights,
        cells,
        area: cache.store("areadinf.area", COMPRESSED),
        state: cache.store("areadinf.state", COMPRESSED),
        border: BorderTable::new(spec, T::Packed::default()),
        waiting: BorderTable::new(spec, 0),
        active: AtomicU64::new(0),
    };
    let mut work: Vec<_> = (0..spec.tile_count()).collect();
    let mut rounds = 0;
    let mut settled = 0u64;
    let mut visits = 0u64;
    while !work.is_empty() {
        visits += work.len() as u64;
        let results = workers::map(threads, work.len(), |i| {
            solve.visit(spec.id_at(work[i]), rounds == 0)
        })?;
        rounds += 1;
        let mut pending = vec![false; spec.tile_count()];
        for (&t, (n, changed)) in work.iter().zip(results) {
            settled += n as u64;
            if changed {
                schedule_neighbors(spec, &mut pending, spec.id_at(t));
            }
        }
        work = (0..spec.tile_count()).filter(|&t| pending[t]).collect();
    }
    profile::count("areadinf.tiled.rounds", rounds);
    profile::count("areadinf.tiled.visits", visits);
    profile::count("areadinf.tiled.settled_cells", settled);
    if settled != solve.active.load(Relaxed) {
        return Err(Error::Invalid(solve.cycle()?.to_string()));
    }
    Ok((solve.area, solve.state))
}
