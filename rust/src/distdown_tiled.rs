// SPDX-License-Identifier: GPL-3.0-only
//! Bounded-memory tiled D-infinity distance down (`DinfDistDown`, HAND).
//!
//! The traversal of [`crate::distdown`] runs from the stream upstream: a cell
//! is evaluated once every cell it drains to is final. Here each tile drains
//! the cells it can settle, publishes the final results of its perimeter
//! cells in a [`BorderTable`], and wakes its neighbors, which settle the
//! cells that drain into those results. A tile is revisited whenever a
//! neighbor publishes new perimeter results that one of its waiting
//! perimeter cells needs, until no tile can settle another cell.
//!
//! Every cell is evaluated by the same per-cell kernel as the in-memory
//! drivers ([`crate::distdown`]), from the same final receiver values, so
//! the result is bit-identical to [`crate::distdown::try_dinf_dist_down`] for every
//! tile size and thread count. Cells left unsettled lie on a cycle of flow
//! angles or drain into one before reaching the stream; they are reported
//! with the same [`FlowCycle::DinfDistDown`] (count and first cell in
//! row-major order) as the in-memory run.
//!
//! Memory: the inputs, the per-cell states and the results are tile layers
//! in a [`TileCache`] (compressed or spilled within its budget); only the
//! perimeters ([`border_bytes`]) and each worker's tile buffers
//! ([`WORKER_BYTES_PER_CELL`]) are held outside it.

use crate::areadinf::Fractions;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

use crate::dinf_tiled::Frame;
use crate::distdown::{
    DISTANCE_NODATA, DistDownInput, Distance, Method, Neighbors, Statistic, evaluate_cell,
    missing_exact, pythagoras, step_lengths,
};
use crate::tiling::{
    BorderTable, CacheConfig, Error, Result, StoreOptions, TileCache, TileId, TileSpec, TileStore,
};

/// Tiles stay uncompressed while the cache has room: a tile is read again
/// on every visit, and the cache compresses or spills the coldest tiles when
/// the budget is reached.
const LAYER: StoreOptions = StoreOptions {
    prefilter: None,
    initial: crate::tiling::Tier::Ram,
};
use crate::{FlowCycle, OPPOSITE, profile};

/// A cell with a flow angle that is not final yet.
const PENDING: u8 = 0;
/// A cell whose result is final.
const DONE: u8 = 1;
/// A cell without a flow angle (nodata), or outside the raster.
const INACTIVE: u8 = 2;
/// The stored states of final and inactive cells; a pending cell stores
/// its count of receivers not final yet (at most 8).
const STORED_DONE: u8 = 254;
const STORED_INACTIVE: u8 = 255;

/// Working bytes per halo cell of one worker: horizontal and vertical
/// results, elevations and weights (4 bytes each), statuses, pending counts
/// and receiver masks (1 byte each), the ready stack (4 bytes) and the
/// decoded core layers (angles, results: 4 bytes each; streams, states,
/// receivers: 1 byte each).
pub const WORKER_BYTES_PER_CELL: u64 = 44;

/// A perimeter cell as its neighbors see it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slot {
    horizontal: f32,
    vertical: f32,
    state: u8,
}

const OUTSIDE: Slot = Slot {
    horizontal: DISTANCE_NODATA,
    vertical: DISTANCE_NODATA,
    state: INACTIVE,
};

/// Bytes per perimeter cell held outside the cache: the published result
/// (12), elevation and weight samples (4 each) and the waiting mask (1).
const PERIMETER_BYTES_PER_CELL: u64 = 21;

/// Bytes of the perimeter tables of a run over `spec`.
pub fn border_bytes(spec: TileSpec) -> u64 {
    let (w, h) = spec.tile_size();
    spec.tile_count() as u64 * (PERIMETER_BYTES_PER_CELL * 2 * (w + h) as u64 + 256)
}

/// The method and the inputs' nodata values of a tiled run.
#[derive(Clone, Copy, Debug)]
pub struct DistDownOptions {
    pub distance: Distance,
    pub statistic: Statistic,
    /// The edge check (`false` for `-nc`).
    pub check_contamination: bool,
    /// The angles' nodata, compared as TauDEM's `isNodata` does.
    pub angle_nodata: f32,
    /// The elevations' nodata when elevations are given; required for every
    /// distance except `Horizontal`, and ignored for it.
    pub elevation_nodata: Option<f32>,
    /// The weights' nodata when weights are given; ignored for `Vertical`.
    pub weight_nodata: Option<f32>,
}

/// The input layers of a tiled run, filled tile by tile with the `put_*`
/// methods, then solved with [`DistDownTiles::solve`].
pub struct DistDownTiles {
    spec: TileSpec,
    method: Method,
    angle_nodata: f32,
    nodata: (f32, f32),
    angles: TileStore<f32>,
    streams: TileStore<u8>,
    elevations: Option<(TileStore<f32>, BorderTable<f32>)>,
    weights: Option<(TileStore<f32>, BorderTable<f32>)>,
    slots: BorderTable<Slot>,
}

impl DistDownTiles {
    pub fn new(spec: TileSpec, cache: &TileCache, options: DistDownOptions) -> Result<Self> {
        let elevation_nodata = options
            .elevation_nodata
            .filter(|_| options.distance != Distance::Horizontal);
        if options.distance != Distance::Horizontal && elevation_nodata.is_none() {
            return Err(Error::Invalid(
                "elevations are required for -m v, p and s".into(),
            ));
        }
        let weight_nodata = options
            .weight_nodata
            .filter(|_| options.distance != Distance::Vertical);
        let layer = |name, nodata: Option<f32>| {
            nodata.map(|_| (cache.store(name, LAYER), BorderTable::new(spec, 0.0)))
        };
        Ok(Self {
            spec,
            method: Method {
                distance: options.distance,
                statistic: options.statistic,
                check_contamination: options.check_contamination,
                elevations: elevation_nodata.is_some(),
                weights: weight_nodata.is_some(),
            },
            angle_nodata: options.angle_nodata,
            nodata: (
                elevation_nodata.unwrap_or(0.0),
                weight_nodata.unwrap_or(0.0),
            ),
            angles: cache.store("dinfdistdown.angles", LAYER),
            streams: cache.store("dinfdistdown.streams", LAYER),
            elevations: layer("dinfdistdown.elevations", elevation_nodata),
            weights: layer("dinfdistdown.weights", weight_nodata),
            slots: BorderTable::new(spec, OUTSIDE),
        })
    }

    /// Whether the run reads elevations (`-fel`).
    pub fn needs_elevations(&self) -> bool {
        self.elevations.is_some()
    }

    /// Whether the run reads weights (`-wg`).
    pub fn needs_weights(&self) -> bool {
        self.weights.is_some()
    }

    fn check_len(&self, id: TileId, len: usize) -> Result<()> {
        let cells = self.spec.rect(id).cells();
        if len == cells {
            Ok(())
        } else {
            Err(Error::Invalid(format!(
                "{len} values for tile {id:?} of {cells} cells"
            )))
        }
    }

    /// Tile `id`'s flow angles, row-major over its core.
    pub fn put_angles(&self, id: TileId, angles: Vec<f32>) -> Result<()> {
        self.check_len(id, angles.len())?;
        let rect = self.spec.rect(id);
        let (w, h) = (rect.width, rect.height);
        let nodata = self.angle_nodata;
        self.slots.update(id, |border| {
            for (x, y) in perimeter_cells(w, h) {
                let state = if missing_exact(angles[y * w + x], nodata) {
                    INACTIVE
                } else {
                    PENDING
                };
                border.set(x, y, Slot { state, ..OUTSIDE });
            }
        });
        self.angles.put_owned(id, angles)
    }

    /// Tile `id`'s stream samples; a cell is on the stream where its sample
    /// is >= 1 (NaN is not).
    pub fn put_streams(&self, id: TileId, streams: &[f32]) -> Result<()> {
        self.check_len(id, streams.len())?;
        self.streams
            .put_owned(id, streams.iter().map(|&s| u8::from(s >= 1.0)).collect())
    }

    /// Tile `id`'s filled elevations.
    pub fn put_elevations(&self, id: TileId, elevations: Vec<f32>) -> Result<()> {
        put_layer(self, &self.elevations, "elevations", id, elevations)
    }

    /// Tile `id`'s weights.
    pub fn put_weights(&self, id: TileId, weights: Vec<f32>) -> Result<()> {
        put_layer(self, &self.weights, "weights", id, weights)
    }

    /// Runs the traversal on `threads` workers. The outer error is a tiling
    /// failure; the inner one the cells left on or draining into a cycle.
    pub fn solve(
        self,
        threads: usize,
        spacing: &[(f64, f64)],
    ) -> Result<std::result::Result<TiledDistance, FlowCycle>> {
        let spec = self.spec;
        if spacing.len() != 1 && spacing.len() != spec.raster_height() {
            return Err(Error::Invalid(
                "spacing must be one pair or one per row".into(),
            ));
        }
        let cache = self.angles.cache();
        let pythagoras = self.method.distance == Distance::Pythagoras;
        let solve = Solve {
            rows: spacing.iter().copied().map(Fractions::new).collect(),
            lengths: step_lengths(spacing),
            state: cache.store("dinfdistdown.state", LAYER),
            routes: cache.store("dinfdistdown.routes", LAYER),
            horizontal: cache.store("dinfdistdown.horizontal", LAYER),
            vertical: pythagoras.then(|| cache.store("dinfdistdown.vertical", LAYER)),
            waiting: BorderTable::new(spec, 0),
            tiles: self,
        };
        let totals = worklist(spec, threads, |t, initialize| {
            solve.visit(spec.id_at(t), initialize)
        })?;
        let Totals {
            visits,
            loads,
            settled,
            active,
        } = totals;
        profile::count("dinfdistdown.tiled.visits", visits);
        profile::count("dinfdistdown.tiled.loads", loads);
        profile::count("dinfdistdown.tiled.settled_cells", settled);
        let Solve {
            tiles,
            state,
            horizontal,
            vertical,
            ..
        } = solve;
        if settled != active {
            return Ok(Err(unsettled(spec, &state)?));
        }
        // Free the inputs before the caller writes the results.
        drop(tiles);
        drop(state);
        Ok(Ok(TiledDistance {
            horizontal,
            vertical,
        }))
    }
}

#[derive(Default)]
struct Totals {
    visits: u64,
    loads: u64,
    settled: u64,
    active: u64,
}

/// Stack of each spawned worker thread, as in `tiling::workers`.
const STACK_BYTES: usize = 8 << 20;

const IDLE: u8 = 0;
const QUEUED: u8 = 1;
const RUNNING: u8 = 2;
/// Running, and a neighbor published since its visit read the perimeters.
const STALE: u8 = 3;

struct Queue {
    ready: VecDeque<usize>,
    status: Vec<u8>,
    initialized: Vec<bool>,
    running: usize,
    totals: Totals,
    failure: Option<Error>,
}

/// Visits tiles on `threads` workers without rounds: every tile once to
/// start (`visit(t, true)`), then a tile again whenever a neighbor
/// publishes new perimeter results (`visit(t, false)`), until no visit
/// publishes. A tile that is running when a neighbor publishes runs again.
fn worklist(
    spec: TileSpec,
    threads: usize,
    visit: impl Fn(usize, bool) -> Result<Visit> + Sync,
) -> Result<Totals> {
    let tiles = spec.tile_count();
    let queue = Mutex::new(Queue {
        ready: (0..tiles).collect(),
        status: vec![QUEUED; tiles],
        initialized: vec![false; tiles],
        running: 0,
        totals: Totals::default(),
        failure: None,
    });
    let wake = Condvar::new();
    let lock = || queue.lock().unwrap_or_else(|p| p.into_inner());
    let work = || {
        let mut q = lock();
        loop {
            if q.failure.is_some() || (q.ready.is_empty() && q.running == 0) {
                wake.notify_all();
                return;
            }
            let Some(t) = q.ready.pop_front() else {
                q = wake.wait(q).unwrap_or_else(|p| p.into_inner());
                continue;
            };
            q.status[t] = RUNNING;
            q.running += 1;
            let initialize = !q.initialized[t];
            q.initialized[t] = true;
            drop(q);
            let outcome = visit(t, initialize);
            q = lock();
            q.running -= 1;
            match outcome {
                Err(error) => {
                    q.failure.get_or_insert(error);
                }
                Ok(outcome) => {
                    q.totals.visits += 1;
                    q.totals.loads += u64::from(outcome.loaded);
                    q.totals.settled += outcome.settled;
                    q.totals.active += outcome.active;
                    if outcome.changed {
                        for k in 1..9 {
                            if let Some(n) = spec.neighbor(spec.id_at(t), k) {
                                let n = spec.index(n);
                                match q.status[n] {
                                    IDLE => {
                                        q.status[n] = QUEUED;
                                        q.ready.push_back(n);
                                    }
                                    RUNNING => q.status[n] = STALE,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            if q.status[t] == STALE {
                q.status[t] = QUEUED;
                q.ready.push_back(t);
            } else {
                q.status[t] = IDLE;
            }
            wake.notify_all();
        }
    };
    std::thread::scope(|scope| {
        // As in `tiling::workers`: a thread that cannot be spawned leaves
        // its share to the threads that run.
        for _ in 1..threads.max(1).min(tiles) {
            let spawned = std::thread::Builder::new()
                .name("taudem-tile".into())
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, work);
            if spawned.is_err() {
                break;
            }
        }
        work();
    });
    let q = queue.into_inner().unwrap_or_else(|p| p.into_inner());
    match q.failure {
        Some(error) => Err(error),
        None => Ok(q.totals),
    }
}

fn put_layer(
    tiles: &DistDownTiles,
    layer: &Option<(TileStore<f32>, BorderTable<f32>)>,
    name: &str,
    id: TileId,
    values: Vec<f32>,
) -> Result<()> {
    let (store, border) = layer
        .as_ref()
        .ok_or_else(|| Error::Invalid(format!("this run does not use {name}")))?;
    tiles.check_len(id, values.len())?;
    border.set_from_tile(id, &values)?;
    store.put_owned(id, values)
}

/// The tile-local `(x, y)` of the perimeter cells of a `w x h` tile, each
/// once.
fn perimeter_cells(w: usize, h: usize) -> impl Iterator<Item = (usize, usize)> {
    let top = (0..w).map(|x| (x, 0));
    let sides = (1..h.saturating_sub(1)).flat_map(move |y| {
        [(0, y), (w - 1, y)]
            .into_iter()
            .take(if w == 1 { 1 } else { 2 })
    });
    let bottom = (0..if h > 1 { w } else { 0 }).map(move |x| (x, h - 1));
    top.chain(sides).chain(bottom)
}

/// The final distances of a tiled run, taken tile by tile.
pub struct TiledDistance {
    horizontal: TileStore<f32>,
    vertical: Option<TileStore<f32>>,
}

impl TiledDistance {
    /// Takes tile `id`'s output samples, row-major over its core; nodata is
    /// [`DISTANCE_NODATA`].
    pub fn take(&self, id: TileId) -> Result<Vec<f32>> {
        let missing = || Error::Invalid(format!("missing distance tile {id:?}"));
        let mut horizontal = self.horizontal.take(id)?.ok_or_else(missing)?;
        if let Some(vertical) = &self.vertical {
            let vertical = vertical.take(id)?.ok_or_else(missing)?;
            for (h, v) in horizontal.iter_mut().zip(vertical) {
                *h = pythagoras(*h, v);
            }
        }
        Ok(horizontal)
    }
}

/// What one visit of a tile did.
#[derive(Default)]
struct Visit {
    settled: u64,
    /// Cells with an angle (first visit only).
    active: u64,
    /// Whether the tile was loaded (not skipped by the perimeter check).
    loaded: bool,
    /// Whether it published new perimeter results.
    changed: bool,
}

struct Solve {
    tiles: DistDownTiles,
    rows: Vec<Fractions>,
    lengths: Vec<[f32; 9]>,
    /// Per core cell: [`STORED_DONE`], [`STORED_INACTIVE`], or for a
    /// pending cell the number of its receivers not final yet.
    state: TileStore<u8>,
    /// Per core cell with an angle: its receivers, as a direction mask.
    routes: TileStore<u8>,
    horizontal: TileStore<f32>,
    vertical: Option<TileStore<f32>>,
    /// Per perimeter cell whose internal receivers are all final: the
    /// directions of the receivers in neighboring tiles it still waits for.
    waiting: BorderTable<u8>,
}

impl Solve {
    /// Whether a waiting perimeter cell of tile `id` now has every receiver
    /// it waits for final.
    fn can_progress(&self, id: TileId, frame: &Frame) -> bool {
        let grid = frame.grid;
        let stride = grid.width();
        let ring = self.tiles.slots.ring(id, OUTSIDE);
        let waiting = self.waiting.read(id);
        frame.perimeter().any(|i| {
            let mask = waiting.get(i % stride - 1, i / stride - 1).unwrap_or(0);
            mask != 0
                && (1..9).all(|k| {
                    mask & (1 << (k - 1)) == 0
                        || frame.ring_cell(&ring, grid.offset(i, k)).state == DONE
                })
        })
    }

    fn spacing_row(&self, frame: &Frame, i: usize) -> usize {
        if self.rows.len() == 1 {
            0
        } else {
            frame.row(i)
        }
    }

    fn visit(&self, id: TileId, initialize: bool) -> Result<Visit> {
        let tiles = &self.tiles;
        let frame = Frame::new(tiles.spec, id)?;
        if !initialize && !self.can_progress(id, &frame) {
            return Ok(Visit::default());
        }
        let grid = frame.grid;
        let stride = grid.width();
        let (bw, bh) = (stride, grid.height());
        let cw = bw - 2;
        let core_index = |i: usize| (i / bw - 1) * cw + i % bw - 1;
        let cells = grid.cells();
        let pythagoras = self.vertical.is_some();

        let mut angles = Vec::new();
        tiles.angles.get_into(id, &mut angles)?;
        let mut streams = Vec::new();
        tiles.streams.get_into(id, &mut streams)?;

        // Per halo cell: its status, and for a pending core cell the
        // number of its receivers not final yet and its receivers.
        let mut core_state = Vec::new();
        let mut core_routes = Vec::new();
        let mut core_h = Vec::new();
        let mut core_v = Vec::new();
        let mut active = 0u64;
        let mut status = vec![INACTIVE; cells];
        let mut count = vec![0u8; cells];
        let mut routes = vec![0u8; cells];
        let (mut h, mut v) = if initialize {
            for (i, &a) in frame.core().zip(&angles) {
                if !missing_exact(a, tiles.angle_nodata) {
                    status[i] = PENDING;
                    routes[i] = self.rows[self.spacing_row(&frame, i)].directions(a);
                    active += 1;
                }
            }
            (
                vec![DISTANCE_NODATA; cells],
                if pythagoras {
                    vec![DISTANCE_NODATA; cells]
                } else {
                    Vec::new()
                },
            )
        } else {
            self.state.get_into(id, &mut core_state)?;
            self.routes.get_into(id, &mut core_routes)?;
            for ((i, &s), &r) in frame.core().zip(&core_state).zip(&core_routes) {
                match s {
                    STORED_INACTIVE => {}
                    STORED_DONE => status[i] = DONE,
                    n => {
                        status[i] = PENDING;
                        count[i] = n;
                        routes[i] = r;
                    }
                }
            }
            self.horizontal.get_into(id, &mut core_h)?;
            let v = match &self.vertical {
                Some(store) => {
                    store.get_into(id, &mut core_v)?;
                    frame.expand(&core_v, DISTANCE_NODATA)
                }
                None => Vec::new(),
            };
            (frame.expand(&core_h, DISTANCE_NODATA), v)
        };

        // The ring: what the neighbors have published.
        let ring = tiles.slots.ring(id, OUTSIDE);
        let ring_cells = (0..bw)
            .chain((1..bh - 1).flat_map(|y| [y * bw, y * bw + bw - 1]))
            .chain((bh - 1) * bw..bh * bw);
        for i in ring_cells {
            let slot = frame.ring_cell(&ring, i);
            status[i] = slot.state;
            h[i] = slot.horizontal;
            if pythagoras {
                v[i] = slot.vertical;
            }
        }
        drop(ring);

        // Count the receivers not final yet: of every cell on the first
        // visit, and later of the perimeter cells only, whose receivers in
        // other tiles may have become final since. An interior cell's count
        // is kept up to date by the visits themselves.
        let pending_receivers = |i: usize, status: &[u8], routes: &[u8]| -> u8 {
            if streams[core_index(i)] != 0 {
                return 0;
            }
            let mut n = 0u8;
            let mut each = routes[i];
            while each != 0 {
                let k = each.trailing_zeros() as usize + 1;
                each &= each - 1;
                if status[grid.offset(i, k)] == PENDING {
                    n += 1;
                }
            }
            n
        };
        let mut stack: Vec<u32> = Vec::new();
        let mut seed = |i: usize, count: &mut [u8]| {
            if status[i] == PENDING {
                count[i] = pending_receivers(i, &status, &routes);
                if count[i] == 0 {
                    stack.push(i as u32);
                }
            }
        };
        if initialize {
            frame.core().for_each(|i| seed(i, &mut count));
        } else {
            frame.perimeter().for_each(|i| seed(i, &mut count));
        }

        let load_layer = |layer: &Option<(TileStore<f32>, BorderTable<f32>)>| -> Result<Vec<f32>> {
            match layer {
                Some((store, border)) if !stack.is_empty() => frame.load(id, store, border, 0.0),
                _ => Ok(Vec::new()),
            }
        };
        let z = load_layer(&tiles.elevations)?;
        let w = load_layer(&tiles.weights)?;

        let mut settled = 0u64;
        let mut published: Vec<u32> = Vec::new();
        while let Some(i) = stack.pop().map(|i| i as usize) {
            let c = core_index(i);
            let r = self.spacing_row(&frame, i);
            let (hv, vv) = evaluate_cell(
                &tiles.method,
                streams[c] != 0,
                angles[c],
                &self.rows[r],
                &self.lengths[r],
                Neighbors {
                    receiver: |k| Some(grid.offset(i, k)),
                    horizontal: |j| h[j],
                    vertical: |j| v[j],
                    elevation: |j| z[j],
                    weight: |j| w[j],
                },
                if z.is_empty() { 0.0 } else { z[i] },
                tiles.nodata,
            );
            h[i] = hv;
            if pythagoras {
                v[i] = vv;
            }
            status[i] = DONE;
            settled += 1;
            let (x, y) = (i % bw, i / bw);
            if x == 1 || y == 1 || x + 2 == bw || y + 2 == bh {
                published.push(i as u32);
            }
            // Release the pending cells of this tile that drain here.
            for (k, &back) in OPPOSITE.iter().enumerate().skip(1) {
                let j = grid.offset(i, k);
                if frame.owns(j)
                    && status[j] == PENDING
                    && routes[j] & (1 << (back - 1)) != 0
                    && count[j] > 0
                {
                    count[j] -= 1;
                    if count[j] == 0 {
                        stack.push(j as u32);
                    }
                }
            }
        }

        let changed = !published.is_empty();
        if changed {
            tiles.slots.update(id, |border| {
                for &i in &published {
                    let i = i as usize;
                    border.set(
                        i % stride - 1,
                        i / stride - 1,
                        Slot {
                            horizontal: h[i],
                            vertical: if pythagoras { v[i] } else { DISTANCE_NODATA },
                            state: DONE,
                        },
                    );
                }
            });
        }
        if initialize || settled != 0 {
            self.waiting.update(id, |wait| {
                for i in frame.perimeter() {
                    let mut mask = 0u8;
                    if status[i] == PENDING {
                        let mut each = routes[i];
                        while each != 0 {
                            let k = each.trailing_zeros() as usize + 1;
                            each &= each - 1;
                            let j = grid.offset(i, k);
                            if status[j] == PENDING {
                                if frame.owns(j) {
                                    // Wakes with this tile's own cells.
                                    mask = 0;
                                    break;
                                }
                                mask |= 1 << (k - 1);
                            }
                        }
                    }
                    wait.set(i % stride - 1, i / stride - 1, mask);
                }
            });
            core_state.clear();
            core_state.extend(frame.core().map(|i| match status[i] {
                PENDING => count[i],
                DONE => STORED_DONE,
                _ => STORED_INACTIVE,
            }));
            self.state.put_owned(id, core_state)?;
            if initialize {
                core_routes.clear();
                core_routes.extend(frame.core().map(|i| routes[i]));
                self.routes.put_owned(id, core_routes)?;
            }
            core_h.clear();
            core_h.extend(frame.core().map(|i| h[i]));
            self.horizontal.put_owned(id, core_h)?;
            if let Some(store) = &self.vertical {
                core_v.clear();
                core_v.extend(frame.core().map(|i| v[i]));
                store.put_owned(id, core_v)?;
            }
        }
        Ok(Visit {
            settled,
            active,
            loaded: true,
            changed,
        })
    }
}

/// The cells no visit could settle, as [`crate::distdown::try_dinf_dist_down`] reports
/// them: how many, and the first in row-major order.
fn unsettled(spec: TileSpec, state: &TileStore<u8>) -> Result<FlowCycle> {
    let mut cells = 0u64;
    let mut first: Option<(usize, usize)> = None;
    let mut values = Vec::new();
    for id in spec.row_major() {
        state.get_into(id, &mut values)?;
        let rect = spec.rect(id);
        for (i, &s) in values.iter().enumerate() {
            if s != STORED_DONE && s != STORED_INACTIVE {
                cells += 1;
                let at = (rect.y + i / rect.width, rect.x + i % rect.width);
                first = Some(first.map_or(at, |f| f.min(at)));
            }
        }
    }
    let (row, column) = first.unwrap_or_default();
    Ok(FlowCycle::DinfDistDown {
        cells,
        first: (column, row),
    })
}

/// [`crate::distdown::try_dinf_dist_down`] on `tile_width x tile_height` tiles: cuts
/// the in-memory input into tiles, solves them on `threads` workers with a
/// tile cache of `cache_bytes` (spilling to `scratch_dir`, if given) and
/// assembles the result. For tests and small rasters; the CLI streams tiles
/// from and to disk instead.
pub fn try_dinf_dist_down_tiled(
    input: &DistDownInput<'_>,
    tile_width: usize,
    tile_height: usize,
    threads: usize,
    cache: CacheConfig,
) -> Result<std::result::Result<Vec<f32>, FlowCycle>> {
    let grid = input.grid;
    let spec = TileSpec::new(grid.width(), grid.height(), tile_width, tile_height)?;
    let cache = TileCache::new(cache);
    let tiles = DistDownTiles::new(
        spec,
        &cache,
        DistDownOptions {
            distance: input.distance,
            statistic: input.statistic,
            check_contamination: input.check_contamination,
            angle_nodata: input.angle_nodata,
            elevation_nodata: input.elevations.map(|(_, nodata)| nodata),
            weight_nodata: input.weights.map(|(_, nodata)| nodata),
        },
    )?;
    let cut = |values: &[f32], id: TileId| -> Vec<f32> {
        let rect = spec.rect(id);
        (rect.y..rect.bottom())
            .flat_map(|y| {
                let start = y * grid.width() + rect.x;
                values[start..start + rect.width].iter().copied()
            })
            .collect()
    };
    for id in spec.row_major() {
        tiles.put_angles(id, cut(input.angles, id))?;
        tiles.put_streams(id, &cut(input.streams, id))?;
        if tiles.needs_elevations() {
            tiles.put_elevations(id, cut(input.elevations.expect("elevations").0, id))?;
        }
        if tiles.needs_weights() {
            tiles.put_weights(id, cut(input.weights.expect("weights").0, id))?;
        }
    }
    let distance = match tiles.solve(threads, input.spacing)? {
        Ok(distance) => distance,
        Err(cycle) => return Ok(Err(cycle)),
    };
    let mut out = vec![DISTANCE_NODATA; grid.cells()];
    for id in spec.row_major() {
        let rect = spec.rect(id);
        let values = distance.take(id)?;
        for (row, chunk) in values.chunks_exact(rect.width).enumerate() {
            let start = (rect.y + row) * grid.width() + rect.x;
            out[start..start + rect.width].copy_from_slice(chunk);
        }
    }
    Ok(Ok(out))
}
