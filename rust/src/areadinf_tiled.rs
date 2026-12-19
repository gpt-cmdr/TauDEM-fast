// SPDX-License-Identifier: GPL-3.0-only
//! Bounded-memory topological traversal of the fractional receiver graph.
//!
//! Each tile drains its ready cells, publishes finalized perimeter samples and
//! wakes adjoining tiles. A tile can be revisited if different flow paths
//! cross its boundary. Each cell is evaluated once, in TauDEM neighbor order,
//! even if the dependency graph of the tiles themselves contains cycles.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::areadinf::Fractions;
use crate::dinf_tiled::{COMPRESSED, Frame, schedule_neighbors};
use crate::tiling::{BorderTable, Error, Result, TileId, TileSpec, TileStore, workers};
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

struct Solve<'a> {
    spec: TileSpec,
    angles: &'a TileStore<f32>,
    directions: &'a BorderTable<f32>,
    spacing: Vec<Fractions>,
    nodata: f32,
    weights: Option<&'a TileStore<f32>>,
    area: TileStore<f32>,
    state: TileStore<u16>,
    border: BorderTable<u64>,
    waiting: BorderTable<u8>,
    /// Cells with an angle.
    active: AtomicU64,
}

impl Solve<'_> {
    fn visit(&self, id: TileId, initialize: bool) -> Result<(usize, bool)> {
        let frame = Frame::new(self.spec, id)?;
        let grid = frame.grid;
        let stride = grid.width();
        if !initialize {
            // Check the perimeter before touching the tile's spillable layers.
            let ring = self.border.ring(id, 0);
            let waiting = self.waiting.read(id);
            if !frame.perimeter().any(|i| {
                let mask = waiting.get(i % stride - 1, i / stride - 1).unwrap();
                mask != 0
                    && (1..9).all(|k| {
                        mask & (1 << (k - 1)) == 0 || frame.ring_cell(&ring, grid.offset(i, k)) != 0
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
        let (mut state, mut area) = if initialize {
            (
                vec![INACTIVE; grid.cells()],
                vec![SCALAR_NODATA; grid.cells()],
            )
        } else {
            self.state.get_into(id, &mut core_state)?;
            self.area.get_into(id, &mut core_area)?;
            (
                frame.expand(&core_state, INACTIVE),
                frame.expand(&core_area, SCALAR_NODATA),
            )
        };
        let mut border = vec![0u64; grid.cells()];
        self.border
            .fill_halo_ring(id, &frame.halo, &mut border, 0)?;
        for (i, (&a, s)) in angle.iter().zip(&mut state).enumerate() {
            if !missing(a, self.nodata) && (initialize || !frame.owns(i)) {
                let directions = u16::from(params(i).directions(a)) << 8;
                *s = directions | (border[i] >> 32) as u16;
                if *s & DONE != 0 {
                    area[i] = f32::from_bits(border[i] as u32);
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
            let mut sum = 0.0f32;
            let mut edge = state[i] & EDGE;
            for k in 1..9 {
                let j = grid.offset(i, k);
                let from = inbound(k);
                if receives(state[j], from) {
                    let upstream = area[j];
                    if (upstream - SCALAR_NODATA).abs() < 1.0e-5 {
                        edge = EDGE;
                    } else {
                        edge |= state[j] & EDGE;
                        let p = params(j).proportion(angle[j], from);
                        sum = (f64::from(sum) + p * f64::from(upstream)) as f32;
                    }
                }
            }
            area[i] = match &weights {
                Some(w) => sum + w[i],
                None => (f64::from(sum) + params(i).width) as f32,
            };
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
                    border[i] = (u64::from(DONE | edge) << 32) | u64::from(area[i].to_bits());
                }
            }
        }

        if changed {
            self.border.update(id, |out| {
                let stride = grid.width();
                for i in frame.perimeter().filter(|&i| border[i] != 0) {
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

pub struct TiledDinfArea {
    area: TileStore<f32>,
    state: TileStore<u16>,
}

impl TiledDinfArea {
    /// Takes a completed tile and forms the checked samples by masking it.
    pub fn take(&self, id: TileId) -> Result<(Vec<f32>, Vec<f32>)> {
        let missing =
            || crate::tiling::Error::Invalid(format!("missing D-infinity area tile {id:?}"));
        let values = self.area.take(id)?.ok_or_else(missing)?;
        let state = self.state.take(id)?.ok_or_else(missing)?;
        let checked = values
            .iter()
            .zip(state)
            .map(|(&v, s)| if s & EDGE != 0 { SCALAR_NODATA } else { v })
            .collect();
        Ok((values, checked))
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
    let cache = angles.cache();
    let solve = Solve {
        spec,
        angles,
        directions,
        spacing: spacing.iter().copied().map(Fractions::new).collect(),
        nodata,
        weights,
        area: cache.store("areadinf.area", COMPRESSED),
        state: cache.store("areadinf.state", COMPRESSED),
        border: BorderTable::new(spec, 0),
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
    Ok(TiledDinfArea {
        area: solve.area,
        state: solve.state,
    })
}
