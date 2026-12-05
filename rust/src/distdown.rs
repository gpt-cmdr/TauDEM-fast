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
//! Floating point follows the C++ exactly: distances and sums are `f32`;
//! each weighted addition `distr + p * term` is evaluated in `f64` (`p` is a
//! double) and stored back to `f32`; `term` itself is `f32` arithmetic.

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::areadinf::Fractions;
use crate::{DX, DY, Grid, OPPOSITE};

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
/// result grids (4 bytes each) and a ready queue that can hold every cell
/// (4 bytes).
pub fn bytes_per_cell(distance: Distance, weights: bool) -> u64 {
    let inputs = 2 + u64::from(distance != Distance::Horizontal) + u64::from(weights);
    let results = 1 + u64::from(distance == Distance::Pythagoras);
    4 * inputs + 2 + 4 * results + 4
}

const INACTIVE: u8 = u8::MAX;
const DONE: u8 = u8::MAX - 1;

/// Distance to the stream along D-infinity flow paths; nodata is
/// [`DISTANCE_NODATA`].
pub fn dinf_dist_down(input: &DistDownInput<'_>) -> Vec<f32> {
    let grid = input.grid;
    let width = grid.width();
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
    let on_stream = |cell: usize| input.streams[cell] >= 1.0;
    let rows: Vec<Fractions> = input.spacing.iter().copied().map(Fractions::new).collect();
    let row_of = |cell: usize| if rows.len() == 1 { 0 } else { cell / width };
    // dist[j][k] in TauDEM: sqrt(dxc^2*d1^2 + dyc^2*d2^2) in double, stored as float.
    let lengths: Vec<[f32; 9]> = input
        .spacing
        .iter()
        .map(|&(dx, dy)| {
            std::array::from_fn(|k| {
                let (x, y) = (DX[k] as f64, DY[k] as f64);
                (dx * dx * x * x + dy * dy * y * y).sqrt() as f32
            })
        })
        .collect();

    // Receivers (directions with a proportion > 0) of every cell with a
    // valid angle.
    let mut outgoing = vec![INACTIVE; grid.cells()];
    outgoing
        .par_chunks_mut(width)
        .zip(input.angles.par_chunks(width))
        .enumerate()
        .for_each(|(row, (routes, chunk))| {
            let fractions = &rows[if rows.len() == 1 { 0 } else { row }];
            for (route, &angle) in routes.iter_mut().zip(chunk) {
                if !missing_exact(angle, input.angle_nodata) {
                    *route = fractions.directions(angle);
                }
            }
        });

    // Number of receivers each cell waits for. Stream cells wait for none.
    let mut pending = vec![INACTIVE; grid.cells()];
    let mut ready = VecDeque::new();
    for i in 0..grid.cells() {
        let routes = outgoing[i];
        if routes == INACTIVE {
            continue;
        }
        let mut count = 0u8;
        if !on_stream(i) {
            each_route(grid, i, routes, |_, j| {
                if outgoing[j] != INACTIVE {
                    count += 1;
                }
            });
        }
        pending[i] = count;
        if count == 0 {
            ready.push_back(i as u32);
        }
    }

    let mut horizontal = vec![DISTANCE_NODATA; grid.cells()];
    // Pythagoras keeps the vertical result separately; every other method
    // has one result grid.
    let mut vertical = match input.distance {
        Distance::Pythagoras => vec![DISTANCE_NODATA; grid.cells()],
        _ => Vec::new(),
    };
    let elevation = |cell: usize| -> Option<f32> {
        let (z, nodata) = input.elevations.expect("elevations");
        (!missing_exact(z[cell], nodata)).then_some(z[cell])
    };

    while let Some(cell) = ready.pop_front() {
        let i = cell as usize;
        let row = row_of(i);
        let fractions = &rows[row];
        let dist = &lengths[row];
        let angle = input.angles[i];

        if on_stream(i) {
            horizontal[i] = 0.0;
            if !vertical.is_empty() {
                vertical[i] = 0.0;
            }
        } else if input.distance != Distance::Horizontal && elevation(i).is_none() {
            // Result stays nodata when the cell's own elevation is unknown.
        } else {
            let here = (input.distance != Distance::Horizontal).then(|| elevation(i).unwrap());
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
                let Some(j) = grid.neighbor(i, i % width, k) else {
                    contaminated = true;
                    continue;
                };
                let downstream = horizontal[j];
                if downstream == DISTANCE_NODATA {
                    contaminated = true;
                    continue;
                }
                let below = match input.distance {
                    Distance::Horizontal => None,
                    _ => match elevation(j) {
                        Some(z) => Some(z),
                        None => {
                            contaminated = true;
                            continue;
                        }
                    },
                };
                sum_p = (f64::from(sum_p) + p) as f32;
                let mut weight = 1.0f32;
                if let Some((w, nodata)) = input.weights
                    && input.distance != Distance::Vertical
                {
                    if missing_exact(w[j], nodata) {
                        contaminated = true;
                    } else {
                        weight = w[j];
                    }
                }
                let step = match input.distance {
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
                    input.distance == Distance::Horizontal && input.statistic == Statistic::Maximum;
                result = combine(input.statistic, result, term, p, first && !start_at_zero);
                if input.distance == Distance::Pythagoras {
                    let term_v = (here.unwrap() - below.unwrap()) + vertical[j];
                    result_v = combine(input.statistic, result_v, term_v, p, first);
                }
                first = false;
            }
            if !((contaminated && input.check_contamination) || sum_p <= 0.0) {
                let finish = |value: f32| match input.statistic {
                    Statistic::Average => value / sum_p,
                    _ => value,
                };
                horizontal[i] = finish(result);
                if input.distance == Distance::Pythagoras {
                    vertical[i] = finish(result_v);
                }
            }
        }

        // Release the cells that drain here.
        grid.for_neighbors(i, 1, |k, j| {
            let routes = outgoing[j];
            if routes == INACTIVE || routes & (1 << (OPPOSITE[k] - 1)) == 0 {
                return;
            }
            let count = &mut pending[j];
            if *count != DONE && *count > 0 {
                *count -= 1;
                if *count == 0 {
                    ready.push_back(j as u32);
                }
            }
        });
        pending[i] = DONE;
    }

    if input.distance == Distance::Pythagoras {
        horizontal
            .par_iter_mut()
            .zip(vertical.par_iter())
            .for_each(|(h, &v)| {
                if v == DISTANCE_NODATA {
                    *h = DISTANCE_NODATA;
                } else if *h != DISTANCE_NODATA {
                    *h = (*h * *h + v * v).sqrt();
                }
            });
    }
    horizontal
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
fn missing_exact(value: f32, nodata: f32) -> bool {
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
}
