// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::{FlowCycle, Grid, OPPOSITE, SCALAR_NODATA, dinf::PI, missing, profile};

const COUNT: u8 = 15;
const EDGE: u8 = 128;
const INACTIVE: u8 = u8::MAX;

/// Specific catchment area. Local input is the row's cell width, or the raw
/// weight sample when a weight raster is provided.
///
/// As in C++ AreaDinf, cells on or downstream of a flow cycle silently stay
/// nodata; [`try_area_dinf`] refuses them.
pub fn area_dinf(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    weights: Option<&[f32]>,
    check_contamination: bool,
) -> Vec<f32> {
    let result = accumulate(grid, angles, nodata, spacing, weights, check_contamination);
    if check_contamination {
        result.into_checked()
    } else {
        result.unchecked
    }
}

/// [`area_dinf`], or an error when the angles contain a flow cycle.
pub fn try_area_dinf(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    weights: Option<&[f32]>,
    check_contamination: bool,
) -> Result<Vec<f32>, FlowCycle> {
    let result = accumulate(grid, angles, nodata, spacing, weights, check_contamination);
    result.check_cycles(grid)?;
    Ok(if check_contamination {
        result.into_checked()
    } else {
        result.unchecked
    })
}

pub struct DualDinfArea {
    pub unchecked: Vec<f32>,
    state: Vec<u8>,
}

impl DualDinfArea {
    /// Cells still waiting for an upstream cell after the traversal are on
    /// a cycle or downstream of one.
    fn check_cycles(&self, grid: Grid) -> Result<(), FlowCycle> {
        let mut waiting = self
            .state
            .iter()
            .enumerate()
            .filter(|&(_, &s)| s != INACTIVE && s & COUNT != 0)
            .map(|(i, _)| i);
        match waiting.next() {
            Some(first) => Err(FlowCycle::Dinf {
                cells: 1 + waiting.count() as u64,
                first: (first % grid.width(), first / grid.width()),
            }),
            None => Ok(()),
        }
    }

    /// Whether this cell is missing from the edge-checked result.
    pub fn checked_missing(&self, cell: usize) -> bool {
        self.unchecked[cell] == SCALAR_NODATA || self.state[cell] & EDGE != 0
    }

    /// Masks the same accumulated values using the propagated edge flags.
    pub fn into_checked(mut self) -> Vec<f32> {
        self.unchecked
            .par_iter_mut()
            .zip(self.state)
            .for_each(|(value, state)| {
                if state & EDGE != 0 {
                    *value = SCALAR_NODATA;
                }
            });
        self.unchecked
    }
}

/// Produces unchecked values and checked masks with one traversal of the
/// fractional flow graph.
pub fn area_dinf_dual(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    weights: Option<&[f32]>,
) -> DualDinfArea {
    accumulate(grid, angles, nodata, spacing, weights, true)
}

/// [`area_dinf_dual`], or an error when the angles contain a flow cycle.
pub fn try_area_dinf_dual(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    weights: Option<&[f32]>,
) -> Result<DualDinfArea, FlowCycle> {
    let result = area_dinf_dual(grid, angles, nodata, spacing, weights);
    result.check_cycles(grid)?;
    Ok(result)
}

pub(crate) struct Fractions {
    pub(crate) width: f64,
    azimuths: [f64; 10],
}

impl Fractions {
    pub(crate) fn new((dx, dy): (f64, f64)) -> Self {
        let diagonal = dy.atan2(dx);
        Self {
            width: dx,
            azimuths: [
                -diagonal,
                0.0,
                diagonal,
                PI / 2.0,
                PI - diagonal,
                PI,
                PI + diagonal,
                1.5 * PI,
                2.0 * PI - diagonal,
                2.0 * PI,
            ],
        }
    }

    /// The lower wrap to east is rounded to float32 before the interpolation.
    #[inline]
    pub(crate) fn proportion(&self, angle: f32, k: usize) -> f64 {
        let mut a = f64::from(angle);
        if k == 1 && a > PI {
            a = f64::from((a - 2.0 * PI) as f32);
        }
        let [lo, center, hi] = [self.azimuths[k - 1], self.azimuths[k], self.azimuths[k + 1]];
        if a <= lo || a >= hi {
            return 0.0;
        }
        let p = if a > center {
            (hi - a) / (hi - center)
        } else {
            (a - lo) / (center - lo)
        };
        if p < 1.0e-5 { 0.0 } else { p }
    }

    pub(crate) fn directions(&self, angle: f32) -> u8 {
        let a = f64::from(angle);
        // Only the rays bracketing the angle can receive flow. Check east
        // again after wrapping, even for angles rounded just above 2π.
        let upper = self.azimuths[2..].partition_point(|&ray| ray <= a) + 2;
        let mut mask = 0;
        if upper > 2 && self.proportion(angle, 1) > 0.0 {
            mask |= 1;
        }
        for k in upper - 1..=upper.min(8) {
            if self.proportion(angle, k) > 0.0 {
                mask |= 1 << (k - 1);
            }
        }
        mask
    }
}

fn accumulate(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    weights: Option<&[f32]>,
    check_contamination: bool,
) -> DualDinfArea {
    assert_eq!(angles.len(), grid.cells());
    assert!(weights.is_none_or(|w| w.len() == grid.cells()));
    assert!(spacing.len() == 1 || spacing.len() == grid.height());
    let rows: Vec<_> = spacing.iter().copied().map(Fractions::new).collect();
    let params = |row| &rows[if rows.len() == 1 { 0 } else { row }];

    let prepare = profile::span("areadinf.prepare");
    let mut outgoing = vec![INACTIVE; grid.cells()];
    outgoing
        .par_chunks_mut(grid.width())
        .zip(angles.par_chunks(grid.width()))
        .enumerate()
        .for_each(|(row, (routes, chunk))| {
            let fractions = params(row);
            for (route, &angle) in routes.iter_mut().zip(chunk) {
                if !missing(angle, nodata) {
                    *route = fractions.directions(angle);
                }
            }
        });
    let mut state = vec![INACTIVE; grid.cells()];
    let mut ready = VecDeque::new();
    for (i, cell) in state.iter_mut().enumerate() {
        if outgoing[i] == INACTIVE {
            continue;
        }
        let mut count = 0;
        let mut contaminated = !grid.interior(i, i % grid.width());
        grid.for_neighbors(i, 1, |k, j| {
            let routes = outgoing[j];
            if routes == INACTIVE {
                contaminated = true;
            } else if routes & (1 << (OPPOSITE[k] - 1)) != 0 {
                count += 1;
            }
        });
        *cell = count | (u8::from(check_contamination && contaminated) * EDGE);
        if count == 0 {
            ready.push_back(i as u32);
        }
    }
    drop(prepare);

    let _traverse = profile::span("areadinf.traverse");
    let mut unchecked = vec![SCALAR_NODATA; grid.cells()];
    while let Some(cell) = ready.pop_front() {
        let i = cell as usize;
        let mut area = 0.0f32;
        let mut contaminated = state[i] & EDGE != 0;
        // Pull in the original E, NE, N, ... order. Each weighted addition
        // is evaluated in double, then stored back to float before the next.
        grid.for_neighbors(i, 1, |k, j| {
            let incoming = usize::from(OPPOSITE[k]);
            if outgoing[j] == INACTIVE || outgoing[j] & (1 << (incoming - 1)) == 0 {
                return;
            }
            let upstream = unchecked[j];
            if (upstream - SCALAR_NODATA).abs() < 1.0e-5 {
                contaminated = true;
            } else {
                contaminated |= state[j] & EDGE != 0;
                let p = params(j / grid.width()).proportion(angles[j], incoming);
                area = (f64::from(area) + p * f64::from(upstream)) as f32;
            }
        });
        unchecked[i] = match weights {
            Some(w) => area + w[i],
            None => (f64::from(area) + params(i / grid.width()).width) as f32,
        };
        if check_contamination && contaminated {
            state[i] |= EDGE;
        }

        let mut routes = outgoing[i];
        let col = i % grid.width();
        while routes != 0 {
            let k = routes.trailing_zeros() as usize + 1;
            routes &= routes - 1;
            if let Some(j) = grid.neighbor(i, col, k)
                && state[j] != INACTIVE
            {
                state[j] -= 1;
                if state[j] & COUNT == 0 {
                    ready.push_back(j as u32);
                }
            }
        }
    }
    DualDinfArea { unchecked, state }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outgoing_mask_matches_tau_dem_proportions() {
        for spacing in [(1.0, 1.0), (4.0, 1.0), (1.0, 4.0)] {
            let fractions = Fractions::new(spacing);
            let rays = fractions.azimuths.into_iter().map(|ray| ray as f32);
            for angle in rays.chain((-2000..7000).map(|a| a as f32 * 0.001)) {
                let expected = (1..9)
                    .filter(|&k| fractions.proportion(angle, k) > 0.0)
                    .fold(0, |mask, k| mask | (1 << (k - 1)));
                assert_eq!(
                    fractions.directions(angle),
                    expected,
                    "{spacing:?}, {angle}"
                );
            }
        }
    }

    #[test]
    fn dual_propagates_edge_flags_along_both_paths() {
        let grid = Grid::new(7, 7).unwrap();
        // Negative angles with no directions are valid terminal cells in
        // TauDEM whenever they differ from the file's nodata sentinel.
        let mut angles = vec![-1.0; grid.cells()];
        let source = 7 * 3 + 2;
        let east = source + 1;
        let northeast = source + 1 - 7;
        angles[source] = (PI / 8.0) as f32;
        angles[source - 1] = -9999.0;
        let spacing = [(2.0, 2.0)];
        let result = area_dinf_dual(grid, &angles, -9999.0, &spacing, None);
        assert_eq!(result.unchecked[source], 2.0);
        assert_eq!(result.unchecked[east], 3.0);
        assert_eq!(result.unchecked[northeast], 3.0);
        let checked = result.into_checked();
        assert_eq!(checked[east], SCALAR_NODATA);
        assert_eq!(checked[northeast], SCALAR_NODATA);
        assert_eq!(checked[7 * 4 + 4], 2.0);
    }
}
