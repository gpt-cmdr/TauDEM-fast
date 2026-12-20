// SPDX-License-Identifier: GPL-3.0-only
//! D-infinity distance down to the stream (`DinfDistDown`), including the
//! vertical drop that is Height Above Nearest Drainage (HAND).
//!
//! Port of TauDEM 5.5.0 `DinfDistDown.cpp` (Tarboton and Tesfa). Each cell's
//! distance is computed from the cells it drains to, so cells are visited in
//! a Kahn order starting at the stream. A cell's value depends only on its
//! downslope neighbours' final values, which makes the result independent of
//! visiting order and of TauDEM's MPI rank count.
//!
//! [`dinf_dist_down`] runs the traversal on the rayon pool without global
//! steps: a cell is evaluated as soon as its last receiver is done, by the
//! thread that finished that receiver, and busy threads share work with idle
//! ones.
//! [`dinf_dist_down_sequential`] visits them one at a time from a single
//! queue and is kept as the reference; both use the same per-cell kernel and
//! give bit-identical results.
//!
//! Cells on a cycle of flow angles, and cells that drain into one before
//! reaching the stream, are never visited. C++ leaves them nodata and exits
//! 0; [`try_dinf_dist_down`] refuses them with [`FlowCycle::DinfDistDown`].
//!
//! Floating point follows the C++ exactly: distances and sums are `f32`;
//! each weighted addition `distr + p * term` is evaluated in `f64` (`p` is a
//! double) and stored back to `f32`; `term` itself is `f32` arithmetic.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use rayon::prelude::*;

use crate::areadinf::Fractions;
use crate::{DX, DY, FlowCycle, Grid, OPPOSITE};

/// TauDEM's `MISSINGFLOAT` (`-FLT_MAX`), the nodata value of the output.
pub const DISTANCE_NODATA: f32 = f32::MIN;

/// `-m h|v|p|s`: what is measured along the flow path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Distance {
    /// Horizontal flow-path length.
    Horizontal,
    /// Vertical drop (HAND when the statistic is `Average`).
    Vertical,
    /// Pythagoras: `sqrt(h^2 + v^2)` of the horizontal and vertical results.
    Pythagoras,
    /// Surface length: the sum of `sqrt(dh^2 + dz^2)` along the path.
    Surface,
}

/// `-m ave|max|min`: how the D-infinity split between two receivers is combined.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Statistic {
    Average,
    Maximum,
    Minimum,
}

pub struct DistDownInput<'a> {
    pub grid: Grid,
    /// D-infinity flow angles and their file nodata.
    /// A sample is nodata only when it is within 1e-5 of `angle_nodata`, as
    /// in TauDEM's `isNodata`; NaN is data with no receivers.
    pub angles: &'a [f32],
    pub angle_nodata: f32,
    /// Filled elevations; required for every method except `Horizontal`.
    pub elevations: Option<(&'a [f32], f32)>,
    /// Stream raster samples; a cell is on the stream when its sample is >= 1
    /// (NaN is not).
    pub streams: &'a [f32],
    /// Optional horizontal-distance weights (`-wg`) and their nodata.
    /// TauDEM ignores weights for `Vertical`.
    pub weights: Option<(&'a [f32], f32)>,
    /// One (dx, dy) pair for a projected grid, or one per row.
    pub spacing: &'a [(f64, f64)],
    pub distance: Distance,
    pub statistic: Statistic,
    /// Set cells whose path leaves the grid or meets nodata to nodata (the
    /// default; `-nc` turns it off).
    pub check_contamination: bool,
}

/// Peak bytes per cell of [`dinf_dist_down`] and its CLI: the input grids
/// (4 bytes each), the receiver masks and pending counts (1 byte each), the
/// result grids while they are written (4 bytes each, atomic) and after
/// conversion (4 bytes each), and the list of starting cells with its
/// per-task copies (up to 4 bytes each).
pub fn bytes_per_cell(distance: Distance, weights: bool) -> u64 {
    let inputs = 2 + u64::from(distance != Distance::Horizontal) + u64::from(weights);
    let results = 1 + u64::from(distance == Distance::Pythagoras);
    4 * inputs + 2 + 8 * results + 8
}

const INACTIVE: u8 = u8::MAX;
const DONE: u8 = u8::MAX - 1;

/// The per-cell computation shared by both drivers.
struct Kernel<'i, 'a> {
    input: &'i DistDownInput<'a>,
    grid: Grid,
    width: usize,
    rows: Vec<Fractions>,
    lengths: Vec<[f32; 9]>,
    method: Method,
}

impl<'i, 'a> Kernel<'i, 'a> {
    fn new(input: &'i DistDownInput<'a>) -> Self {
        let grid = input.grid;
        assert_eq!(input.angles.len(), grid.cells());
        assert_eq!(input.streams.len(), grid.cells());
        if let Some((z, _)) = input.elevations {
            assert_eq!(z.len(), grid.cells(), "elevations must cover the grid");
        }
        if let Some((w, _)) = input.weights {
            assert_eq!(w.len(), grid.cells(), "weights must cover the grid");
        }
        assert!(input.spacing.len() == 1 || input.spacing.len() == grid.height());
        if input.distance != Distance::Horizontal {
            assert!(
                input.elevations.is_some(),
                "-fel is required for -m v, p and s"
            );
        }
        let rows: Vec<Fractions> = input.spacing.iter().copied().map(Fractions::new).collect();
        let lengths = step_lengths(input.spacing);
        Self {
            input,
            grid,
            width: grid.width(),
            rows,
            lengths,
            method: Method::new(input),
        }
    }

    #[inline]
    fn on_stream(&self, cell: usize) -> bool {
        self.input.streams[cell] >= 1.0
    }

    #[inline]
    fn row_of(&self, cell: usize) -> usize {
        if self.rows.len() == 1 {
            0
        } else {
            cell / self.width
        }
    }

    /// Receivers (directions with a proportion > 0) of every cell with a
    /// valid angle; [`INACTIVE`] elsewhere.
    fn outgoing(&self) -> Vec<u8> {
        let mut outgoing = vec![INACTIVE; self.grid.cells()];
        outgoing
            .par_chunks_mut(self.width)
            .zip(self.input.angles.par_chunks(self.width))
            .enumerate()
            .for_each(|(row, (routes, chunk))| {
                let fractions = &self.rows[if self.rows.len() == 1 { 0 } else { row }];
                for (route, &angle) in routes.iter_mut().zip(chunk) {
                    if !missing_exact(angle, self.input.angle_nodata) {
                        *route = fractions.directions(angle);
                    }
                }
            });
        outgoing
    }

    /// Number of active receivers each cell waits for (stream cells wait for
    /// none), and the cells that wait for none, in cell order.
    fn pending(&self, outgoing: &[u8]) -> (Vec<u8>, Vec<u32>) {
        let mut pending = vec![INACTIVE; self.grid.cells()];
        pending
            .par_chunks_mut(self.width)
            .enumerate()
            .for_each(|(row, counts)| {
                for (col, count) in counts.iter_mut().enumerate() {
                    let i = row * self.width + col;
                    let routes = outgoing[i];
                    if routes == INACTIVE {
                        continue;
                    }
                    let mut n = 0u8;
                    if !self.on_stream(i) {
                        each_route(self.grid, i, routes, |_, j| {
                            if outgoing[j] != INACTIVE {
                                n += 1;
                            }
                        });
                    }
                    *count = n;
                }
            });
        let ready = pending
            .par_iter()
            .enumerate()
            .filter_map(|(i, &count)| (count == 0).then_some(i as u32))
            .collect();
        (pending, ready)
    }

    /// The horizontal (or only) result of cell `i` and, for Pythagoras, its
    /// vertical result, from the final results of its receivers.
    #[inline]
    fn evaluate(
        &self,
        i: usize,
        horizontal: impl Fn(usize) -> f32,
        vertical: impl Fn(usize) -> f32,
    ) -> (f32, f32) {
        let input = self.input;
        let row = self.row_of(i);
        let (z, z_nodata) = input.elevations.unwrap_or((&[], 0.0));
        let (w, w_nodata) = input.weights.unwrap_or((&[], 0.0));
        evaluate_cell(
            &self.method,
            self.on_stream(i),
            input.angles[i],
            &self.rows[row],
            &self.lengths[row],
            Neighbors {
                receiver: |k| self.grid.neighbor(i, i % self.width, k),
                horizontal,
                vertical,
                elevation: |j| z[j],
                weight: |j| w[j],
            },
            if input.elevations.is_some() {
                z[i]
            } else {
                0.0
            },
            (z_nodata, w_nodata),
        )
    }

    /// Calls `release` for every cell that drains to `i`.
    #[inline]
    fn donors(&self, i: usize, outgoing: &[u8], mut release: impl FnMut(usize)) {
        self.grid.for_neighbors(i, 1, |k, j| {
            let routes = outgoing[j];
            if routes != INACTIVE && routes & (1 << (OPPOSITE[k] - 1)) != 0 {
                release(j);
            }
        });
    }

    /// The cells a traversal left unvisited, given their final pending
    /// counts: those still waiting for a receiver. Every cell that waits for
    /// nothing (on the stream, or whose receivers are all off the grid or
    /// nodata) starts the traversal, and a cell is released once all of its
    /// receivers are done, so only a cycle, or a path into one that meets no
    /// stream cell first, leaves a cell waiting.
    fn unvisited(&self, pending: impl Fn(usize) -> u8 + Sync) -> Option<FlowCycle> {
        let waiting = |i: &usize| !matches!(pending(*i), 0 | DONE | INACTIVE);
        let cells = self.grid.cells();
        let first = (0..cells).into_par_iter().find_first(waiting)?;
        let count = (first..cells).into_par_iter().filter(waiting).count();
        Some(FlowCycle::DinfDistDown {
            cells: count as u64,
            first: (first % self.width, first / self.width),
        })
    }

    /// TauDEM's Pythagoras post-pass: `sqrt(h^2 + v^2)`, nodata where the
    /// vertical result is nodata.
    fn finish(&self, mut horizontal: Vec<f32>, vertical: &[f32]) -> Vec<f32> {
        if self.input.distance == Distance::Pythagoras {
            horizontal
                .par_iter_mut()
                .zip(vertical.par_iter())
                .for_each(|(h, &v)| *h = pythagoras(*h, v));
        }
        horizontal
    }
}

/// Distance to the stream along D-infinity flow paths; nodata is
/// [`DISTANCE_NODATA`]. Runs on the current rayon pool; the result is
/// bit-identical to [`dinf_dist_down_sequential`] for any thread count.
///
/// There are no global steps or barriers. The cells that wait for nothing
/// (stream cells and cells without active receivers) are handed to the pool
/// in batches; each task evaluates a cell, then releases the cells that drain
/// to it, and a released cell (whose last receiver has just finished) goes on
/// the same task's stack. Large stacks are split and shared with idle
/// threads.
///
/// As in C++ DinfDistDown, cells on a flow cycle or draining into one
/// silently stay nodata; [`try_dinf_dist_down`] refuses them.
pub fn dinf_dist_down(input: &DistDownInput<'_>) -> Vec<f32> {
    parallel(input).0
}

/// [`dinf_dist_down`], or an error when the angles contain a flow cycle.
pub fn try_dinf_dist_down(input: &DistDownInput<'_>) -> Result<Vec<f32>, FlowCycle> {
    let (result, unvisited) = parallel(input);
    unvisited.map_or(Ok(result), Err)
}

/// The parallel traversal, and the cells it could not visit.
fn parallel(input: &DistDownInput<'_>) -> (Vec<f32>, Option<FlowCycle>) {
    let kernel = Kernel::new(input);
    let cells = kernel.grid.cells();
    let outgoing = kernel.outgoing();
    let (counts, seeds) = kernel.pending(&outgoing);
    let pending: Vec<AtomicU8> = counts.into_par_iter().map(AtomicU8::new).collect();
    let pythagoras = input.distance == Distance::Pythagoras;
    let nodata = DISTANCE_NODATA.to_bits();
    let horizontal: Vec<AtomicU32> = (0..cells)
        .into_par_iter()
        .map(|_| AtomicU32::new(nodata))
        .collect();
    let vertical: Vec<AtomicU32> = if pythagoras {
        (0..cells)
            .into_par_iter()
            .map(|_| AtomicU32::new(nodata))
            .collect()
    } else {
        Vec::new()
    };
    let traversal = Traversal {
        kernel: &kernel,
        outgoing: &outgoing,
        pending: &pending,
        horizontal: &horizontal,
        vertical: &vertical,
        pythagoras,
    };
    rayon::scope(|scope| {
        for batch in seeds.chunks(TASK_CELLS) {
            let traversal = &traversal;
            scope.spawn(move |scope| traversal.run(batch.to_vec(), scope));
        }
    });
    let to_f32 = |grid: Vec<AtomicU32>| -> Vec<f32> {
        grid.into_par_iter()
            .map(|a| f32::from_bits(a.into_inner()))
            .collect()
    };
    let unvisited = kernel.unvisited(|i| pending[i].load(Ordering::Relaxed));
    let vertical = to_f32(vertical);
    (kernel.finish(to_f32(horizontal), &vertical), unvisited)
}

/// Cells handed to the pool per task, and half the stack size at which a
/// task gives work away.
const TASK_CELLS: usize = 1024;

/// Shared state of the parallel traversal.
struct Traversal<'t, 'i, 'a> {
    kernel: &'t Kernel<'i, 'a>,
    outgoing: &'t [u8],
    pending: &'t [AtomicU8],
    horizontal: &'t [AtomicU32],
    vertical: &'t [AtomicU32],
    pythagoras: bool,
}

impl Traversal<'_, '_, '_> {
    /// Evaluates the cells on `stack` and every cell they release.
    fn run<'s>(&'s self, mut stack: Vec<u32>, scope: &rayon::Scope<'s>) {
        while let Some(cell) = stack.pop() {
            self.visit(cell as usize, &mut stack);
            if stack.len() >= 2 * TASK_CELLS {
                let shared = stack.split_off(stack.len() - TASK_CELLS);
                scope.spawn(move |scope| self.run(shared, scope));
            }
        }
    }

    /// Evaluates cell `i` (all of its receivers are final) and pushes the
    /// donors it releases.
    ///
    /// Ordering: a result is stored before its cell decrements the pending
    /// counts of its donors (release), and a donor is evaluated by the thread
    /// whose decrement brought its count to zero (acquire). The decrements of
    /// one counter form a release sequence, so that thread sees the results
    /// of every receiver; the result loads themselves can be relaxed.
    #[inline]
    fn visit(&self, i: usize, stack: &mut Vec<u32>) {
        let load = |grid: &[AtomicU32], j: usize| f32::from_bits(grid[j].load(Ordering::Relaxed));
        let (h, v) =
            self.kernel
                .evaluate(i, |j| load(self.horizontal, j), |j| load(self.vertical, j));
        self.horizontal[i].store(h.to_bits(), Ordering::Relaxed);
        if self.pythagoras {
            self.vertical[i].store(v.to_bits(), Ordering::Relaxed);
        }
        self.kernel.donors(i, self.outgoing, |j| {
            // Each donor is released once, by the last of its receivers.
            let count = &self.pending[j];
            let mut current = count.load(Ordering::Relaxed);
            while current != INACTIVE && current != DONE && current > 0 {
                match count.compare_exchange_weak(
                    current,
                    current - 1,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        if current == 1 {
                            stack.push(j as u32);
                        }
                        break;
                    }
                    Err(actual) => current = actual,
                }
            }
        });
    }
}

/// The single-queue reference driver: the same kernel as [`dinf_dist_down`],
/// one cell at a time.
pub fn dinf_dist_down_sequential(input: &DistDownInput<'_>) -> Vec<f32> {
    sequential(input).0
}

/// [`dinf_dist_down_sequential`], or an error when the angles contain a flow
/// cycle, as in [`try_dinf_dist_down`].
pub fn try_dinf_dist_down_sequential(input: &DistDownInput<'_>) -> Result<Vec<f32>, FlowCycle> {
    let (result, unvisited) = sequential(input);
    unvisited.map_or(Ok(result), Err)
}

fn sequential(input: &DistDownInput<'_>) -> (Vec<f32>, Option<FlowCycle>) {
    let kernel = Kernel::new(input);
    let cells = kernel.grid.cells();
    let outgoing = kernel.outgoing();
    let (mut pending, ready) = kernel.pending(&outgoing);
    let mut ready: VecDeque<u32> = ready.into();
    let pythagoras = input.distance == Distance::Pythagoras;
    let mut horizontal = vec![DISTANCE_NODATA; cells];
    // Pythagoras keeps the vertical result separately; every other method
    // has one result grid.
    let mut vertical = if pythagoras {
        vec![DISTANCE_NODATA; cells]
    } else {
        Vec::new()
    };
    while let Some(cell) = ready.pop_front() {
        let i = cell as usize;
        let (h, v) = kernel.evaluate(i, |j| horizontal[j], |j| vertical[j]);
        horizontal[i] = h;
        if pythagoras {
            vertical[i] = v;
        }
        // Release the cells that drain here.
        kernel.donors(i, &outgoing, |j| {
            let count = &mut pending[j];
            if *count != DONE && *count != INACTIVE && *count > 0 {
                *count -= 1;
                if *count == 0 {
                    ready.push_back(j as u32);
                }
            }
        });
        pending[i] = DONE;
    }
    let unvisited = kernel.unvisited(|i| pending[i]);
    (kernel.finish(horizontal, &vertical), unvisited)
}

/// dist[j][k] in TauDEM for each spacing row: sqrt(dxc^2*d1^2 + dyc^2*d2^2)
/// in double, stored as float.
pub(crate) fn step_lengths(spacing: &[(f64, f64)]) -> Vec<[f32; 9]> {
    spacing
        .iter()
        .map(|&(dx, dy)| {
            std::array::from_fn(|k| {
                let (x, y) = (DX[k] as f64, DY[k] as f64);
                (dx * dx * x * x + dy * dy * y * y).sqrt() as f32
            })
        })
        .collect()
}

/// TauDEM's Pythagoras post-pass for one cell: `sqrt(h^2 + v^2)`, nodata
/// where the vertical result is nodata.
#[inline]
pub(crate) fn pythagoras(h: f32, v: f32) -> f32 {
    if v == DISTANCE_NODATA {
        DISTANCE_NODATA
    } else if h != DISTANCE_NODATA {
        (h * h + v * v).sqrt()
    } else {
        h
    }
}

/// What is measured and how, for [`evaluate_cell`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Method {
    pub(crate) distance: Distance,
    pub(crate) statistic: Statistic,
    pub(crate) check_contamination: bool,
    /// Whether elevations are given (required except for `Horizontal`).
    pub(crate) elevations: bool,
    /// Whether weights are given (ignored for `Vertical`).
    pub(crate) weights: bool,
}

impl Method {
    fn new(input: &DistDownInput<'_>) -> Self {
        Self {
            distance: input.distance,
            statistic: input.statistic,
            check_contamination: input.check_contamination,
            elevations: input.elevations.is_some(),
            weights: input.weights.is_some(),
        }
    }
}

/// How [`evaluate_cell`] reads the cells around the one it evaluates. Cell
/// indices are those of the caller's buffer.
pub(crate) struct Neighbors<R, H, V, Z, W> {
    /// The neighbor in direction `k` (1-8), or `None` off the grid.
    pub(crate) receiver: R,
    /// The final horizontal (or only) result of a receiver; nodata when it
    /// is inactive.
    pub(crate) horizontal: H,
    /// The final vertical result of a receiver (Pythagoras only).
    pub(crate) vertical: V,
    /// The raw elevation and weight samples of a receiver.
    pub(crate) elevation: Z,
    pub(crate) weight: W,
}

/// The result of one cell, shared by the in-memory and tiled drivers: its
/// horizontal (or only) result and, for Pythagoras, its vertical result,
/// from the final results of its receivers. `here` is the cell's own raw
/// elevation sample; `nodata` the elevation and weight nodata.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_cell<R, H, V, Z, W>(
    method: &Method,
    on_stream: bool,
    angle: f32,
    fractions: &Fractions,
    dist: &[f32; 9],
    neighbors: Neighbors<R, H, V, Z, W>,
    here: f32,
    (z_nodata, w_nodata): (f32, f32),
) -> (f32, f32)
where
    R: Fn(usize) -> Option<usize>,
    H: Fn(usize) -> f32,
    V: Fn(usize) -> f32,
    Z: Fn(usize) -> f32,
    W: Fn(usize) -> f32,
{
    let pythagoras = method.distance == Distance::Pythagoras;
    if on_stream {
        return (0.0, if pythagoras { 0.0 } else { DISTANCE_NODATA });
    }
    let elevation = |value: f32| (!missing_exact(value, z_nodata)).then_some(value);
    if method.distance != Distance::Horizontal {
        assert!(method.elevations, "elevations");
        if elevation(here).is_none() {
            // Result stays nodata when the cell's own elevation is unknown.
            return (DISTANCE_NODATA, DISTANCE_NODATA);
        }
    }
    let here = (method.distance != Distance::Horizontal).then(|| elevation(here).unwrap());
    let mut contaminated = false;
    let mut sum_p = 0.0f32;
    let mut result = 0.0f32;
    let mut result_v = 0.0f32;
    let mut first = true;
    for (k, &length) in dist.iter().enumerate().skip(1) {
        let p = fractions.proportion(angle, k);
        // NaN angles give NaN proportions, which TauDEM's `p > 0` rejects.
        if p.is_nan() || p <= 0.0 {
            continue;
        }
        let Some(j) = (neighbors.receiver)(k) else {
            contaminated = true;
            continue;
        };
        let downstream = (neighbors.horizontal)(j);
        if downstream == DISTANCE_NODATA {
            contaminated = true;
            continue;
        }
        let below = match method.distance {
            Distance::Horizontal => None,
            _ => match elevation((neighbors.elevation)(j)) {
                Some(z) => Some(z),
                None => {
                    contaminated = true;
                    continue;
                }
            },
        };
        sum_p = (f64::from(sum_p) + p) as f32;
        let mut weight = 1.0f32;
        if method.weights && method.distance != Distance::Vertical {
            let w = (neighbors.weight)(j);
            if missing_exact(w, w_nodata) {
                contaminated = true;
            } else {
                weight = w;
            }
        }
        let step = match method.distance {
            Distance::Horizontal | Distance::Pythagoras => length * weight,
            Distance::Vertical => here.unwrap() - below.unwrap(),
            Distance::Surface => {
                let dz = here.unwrap() - below.unwrap();
                let dh = length * weight;
                (dz * dz + dh * dh).sqrt()
            }
        };
        let term = step + downstream;
        // TauDEM's horizontal maximum starts from zero; every other
        // maximum and every minimum starts from the first receiver.
        let start_at_zero =
            method.distance == Distance::Horizontal && method.statistic == Statistic::Maximum;
        result = combine(method.statistic, result, term, p, first && !start_at_zero);
        if pythagoras {
            let term_v = (here.unwrap() - below.unwrap()) + (neighbors.vertical)(j);
            result_v = combine(method.statistic, result_v, term_v, p, first);
        }
        first = false;
    }
    if (contaminated && method.check_contamination) || sum_p <= 0.0 {
        return (DISTANCE_NODATA, DISTANCE_NODATA);
    }
    let finish = |value: f32| match method.statistic {
        Statistic::Average => value / sum_p,
        _ => value,
    };
    (
        finish(result),
        if pythagoras {
            finish(result_v)
        } else {
            DISTANCE_NODATA
        },
    )
}

/// One step of TauDEM's statistic over the receivers, in its precision.
#[inline]
fn combine(statistic: Statistic, current: f32, term: f32, p: f64, first: bool) -> f32 {
    match statistic {
        Statistic::Average => (f64::from(current) + p * f64::from(term)) as f32,
        Statistic::Maximum if first => term,
        Statistic::Maximum => {
            if term > current {
                term
            } else {
                current
            }
        }
        Statistic::Minimum if first => term,
        Statistic::Minimum => {
            if term < current {
                term
            } else {
                current
            }
        }
    }
}

/// TauDEM's `isNodata`: `|value - nodata| < 1e-5` in float. Unlike the
/// crate's `missing`, a non-finite sample is data.
#[inline]
pub(crate) fn missing_exact(value: f32, nodata: f32) -> bool {
    (value - nodata).abs() < 1.0e-5
}

/// Visits the in-grid receivers of `i` given its route mask.
#[inline]
fn each_route(grid: Grid, i: usize, mut routes: u8, mut visit: impl FnMut(usize, usize)) {
    let col = i % grid.width();
    while routes != 0 {
        let k = routes.trailing_zeros() as usize + 1;
        routes &= routes - 1;
        if let Some(j) = grid.neighbor(i, col, k) {
            visit(k, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dinf::PI;

    fn run(
        grid: Grid,
        angles: &[f32],
        z: Option<&[f32]>,
        streams: &[f32],
        distance: Distance,
        statistic: Statistic,
        check: bool,
    ) -> Vec<f32> {
        dinf_dist_down(&DistDownInput {
            grid,
            angles,
            angle_nodata: -9999.0,
            elevations: z.map(|z| (z, -9999.0)),
            streams,
            weights: None,
            spacing: &[(10.0, 10.0)],
            distance,
            statistic,
            check_contamination: check,
        })
    }

    #[test]
    fn straight_east_path_measures_cells_and_drops() {
        // One row of 5 cells flowing east into a stream cell at the end;
        // the row is padded so no path leaves the grid.
        let grid = Grid::new(5, 3).unwrap();
        let mut angles = vec![-9999.0; 15];
        let mut streams = vec![0.0; 15];
        let mut z = vec![-9999.0; 15];
        for c in 0..5 {
            angles[5 + c] = 0.0;
            z[5 + c] = 10.0 - c as f32;
        }
        streams[9] = 1.0;
        let h = run(
            grid,
            &angles,
            Some(&z),
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        assert_eq!(&h[5..10], &[40.0, 30.0, 20.0, 10.0, 0.0]);
        let v = run(
            grid,
            &angles,
            Some(&z),
            &streams,
            Distance::Vertical,
            Statistic::Average,
            false,
        );
        assert_eq!(&v[5..10], &[4.0, 3.0, 2.0, 1.0, 0.0]);
        // With the edge check, padding nodata above and below is not on any
        // path, so the values stand.
        let checked = run(
            grid,
            &angles,
            Some(&z),
            &streams,
            Distance::Vertical,
            Statistic::Average,
            true,
        );
        assert_eq!(&checked[5..10], &[4.0, 3.0, 2.0, 1.0, 0.0]);
        assert_eq!(checked[0], DISTANCE_NODATA);
    }

    #[test]
    fn path_off_the_grid_is_contaminated_only_when_checked() {
        let grid = Grid::new(3, 1).unwrap();
        // Cell 0 drains east to the stream; cell 2 drains east off the grid.
        let angles = [0.0f32, 0.0, 0.0];
        let streams = [0.0f32, 1.0, 0.0];
        let h = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            true,
        );
        assert_eq!(h, vec![10.0, 0.0, DISTANCE_NODATA]);
        // No receiver with a result: nodata even without the check.
        let h = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        assert_eq!(h[2], DISTANCE_NODATA);
    }

    #[test]
    fn edge_check_drops_a_split_that_leaves_the_grid() {
        // Cell (0,1) splits between east, a stream cell, and northeast, off
        // the grid. Checked: nodata. Unchecked: the in-grid share only.
        let grid = Grid::new(3, 2).unwrap();
        let mut angles = vec![-9999.0f32; 6];
        let mut streams = vec![0.0f32; 6];
        angles[1] = (PI / 8.0) as f32;
        angles[2] = 0.0;
        streams[2] = 1.0;
        let checked = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            true,
        );
        let unchecked = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        assert_eq!(checked[1], DISTANCE_NODATA);
        assert!((unchecked[1] - 10.0).abs() < 1e-4, "{}", unchecked[1]);
    }

    #[test]
    fn nan_samples_follow_tau_dem() {
        // A stream cell with a NaN angle is data, so it is 0. A NaN stream
        // sample is not a stream cell: the cell drains east to the stream.
        let grid = Grid::new(3, 1).unwrap();
        let angles = [0.0f32, 0.0, f32::NAN];
        let streams = [f32::NAN, 0.0, 1.0];
        let h = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        assert_eq!(h, vec![20.0, 10.0, 0.0]);
        // A NaN angle off the stream has no receivers: nodata.
        let streams = [0.0f32, 0.0, 0.0];
        let h = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        assert_eq!(h, vec![DISTANCE_NODATA; 3]);
    }

    #[test]
    #[should_panic(expected = "elevations must cover the grid")]
    fn short_elevations_are_rejected() {
        let grid = Grid::new(2, 1).unwrap();
        let short = [1.0f32];
        dinf_dist_down(&DistDownInput {
            grid,
            angles: &[0.0, 0.0],
            angle_nodata: -9999.0,
            elevations: Some((&short, -9999.0)),
            streams: &[0.0, 1.0],
            weights: None,
            spacing: &[(1.0, 1.0)],
            distance: Distance::Vertical,
            statistic: Statistic::Average,
            check_contamination: true,
        });
    }

    #[test]
    fn split_flow_averages_by_proportion() {
        // A cell at (1,1) splits between east and northeast; both are stream.
        let grid = Grid::new(3, 3).unwrap();
        let mut angles = vec![-9999.0f32; 9];
        let mut streams = vec![0.0f32; 9];
        angles[4] = (PI / 8.0) as f32;
        for s in [2usize, 5] {
            angles[s] = 0.0;
            streams[s] = 1.0;
        }
        let h = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Average,
            false,
        );
        let diagonal = (200.0f64).sqrt() as f32;
        let expected = ((0.5 * 10.0f64) as f32 as f64 + 0.5 * f64::from(diagonal)) as f32;
        assert!((h[4] - expected).abs() < 1e-4, "{} {}", h[4], expected);
        let max = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Maximum,
            false,
        );
        assert_eq!(max[4], diagonal);
        let min = run(
            grid,
            &angles,
            None,
            &streams,
            Distance::Horizontal,
            Statistic::Minimum,
            false,
        );
        assert_eq!(min[4], 10.0);
    }

    /// A small deterministic generator for the random-terrain tests.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    struct Terrain {
        grid: Grid,
        angles: Vec<f32>,
        z: Vec<f32>,
        streams: Vec<f32>,
        weights: Vec<f32>,
    }

    /// Random terrain that drains south: angles between south-west and
    /// south-east (so the flow graph has no cycles), split flow, flats in
    /// elevation, about 3% nodata angles, 1% NaN angles, scattered stream
    /// cells and NaN stream samples, elevation and weight nodata.
    fn terrain(width: usize, height: usize, seed: u64) -> Terrain {
        let grid = Grid::new(width, height).unwrap();
        let mut rng = Lcg(seed);
        let n = grid.cells();
        let (mut angles, mut z, mut streams, mut weights) = (
            vec![0.0f32; n],
            vec![0.0f32; n],
            vec![0.0f32; n],
            vec![1.0f32; n],
        );
        for i in 0..n {
            let row = i / width;
            let r = rng.next();
            angles[i] = if r < 0.03 {
                -9999.0
            } else if r < 0.04 {
                f32::NAN
            } else if rng.next() < 0.2 {
                (1.5 * PI) as f32 // straight south, a single receiver
            } else {
                (1.25 * PI + 0.5 * PI * rng.next()) as f32
            };
            // Flats: a quarter of the rows share one elevation.
            let base = (height - row) as f64 * if row.is_multiple_of(4) { 0.0 } else { 0.5 };
            z[i] = if rng.next() < 0.01 {
                -9999.0
            } else {
                (base + rng.next() * 0.25) as f32
            };
            let s = rng.next();
            streams[i] = if row + 1 == height || s < 0.03 {
                1.0
            } else if s < 0.035 {
                f32::NAN
            } else {
                0.0
            };
            weights[i] = if rng.next() < 0.01 {
                -9999.0
            } else {
                (1.0 + 4.0 * rng.next()) as f32
            };
        }
        Terrain {
            grid,
            angles,
            z,
            streams,
            weights,
        }
    }

    fn methods() -> Vec<(Distance, Statistic, bool, bool)> {
        let mut all = Vec::new();
        for distance in [
            Distance::Horizontal,
            Distance::Vertical,
            Distance::Pythagoras,
            Distance::Surface,
        ] {
            for statistic in [Statistic::Average, Statistic::Maximum, Statistic::Minimum] {
                for check in [true, false] {
                    for weighted in [false, true] {
                        all.push((distance, statistic, check, weighted));
                    }
                }
            }
        }
        all
    }

    fn assert_parallel_matches(t: &Terrain, threads: &[usize]) {
        for (distance, statistic, check, weighted) in methods() {
            let input = DistDownInput {
                grid: t.grid,
                angles: &t.angles,
                angle_nodata: -9999.0,
                elevations: Some((&t.z, -9999.0)),
                streams: &t.streams,
                weights: weighted.then_some((&t.weights[..], -9999.0)),
                spacing: &[(10.0, 7.5)],
                distance,
                statistic,
                check_contamination: check,
            };
            let reference = dinf_dist_down_sequential(&input);
            let valid = reference.iter().filter(|&&v| v != DISTANCE_NODATA).count();
            assert!(valid > t.grid.cells() / 20, "too few valid cells: {valid}");
            for &n in threads {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(n)
                    .build()
                    .unwrap();
                let parallel = pool.install(|| dinf_dist_down(&input));
                let differ = reference
                    .iter()
                    .zip(&parallel)
                    .filter(|(a, b)| a.to_bits() != b.to_bits())
                    .count();
                assert_eq!(
                    differ, 0,
                    "{distance:?} {statistic:?} check={check} weights={weighted} threads={n}"
                );
            }
        }
    }

    #[test]
    fn parallel_matches_sequential_bit_for_bit() {
        let t = terrain(97, 61, 7);
        assert_parallel_matches(&t, &[1, 2, 3, 8, 16]);
    }

    #[test]
    fn parallel_matches_sequential_on_a_wide_grid() {
        // Many starting cells and long upstream chains, so tasks split and
        // share their stacks across the pool.
        let t = terrain(3000, 12, 11);
        assert!(t.grid.width() > 2 * TASK_CELLS);
        assert_parallel_matches(&t, &[2, 8, 16]);
    }
}
