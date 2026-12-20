// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::geodesic::specific_area;
use crate::{FlowCycle, Grid, OPPOSITE, SCALAR_NODATA, dinf::PI, missing, profile};

const COUNT: u8 = 15;
const EDGE: u8 = 128;
const INACTIVE: u8 = u8::MAX;

/// The running total: Float32 as in TauDEM, or Float64 for true cell areas.
pub(crate) trait Total: Copy + Into<f64> + Send {
    /// A total with a tile perimeter cell's state in one value; zero is none.
    type Packed: Copy + Default + PartialEq + Send + Sync;
    fn round(value: f64) -> Self;
    fn pack(self, state: u16) -> Self::Packed;
    fn unpack(packed: Self::Packed) -> (Self, u16);
}

impl Total for f32 {
    type Packed = u64;
    fn round(value: f64) -> Self {
        value as f32
    }
    fn pack(self, state: u16) -> u64 {
        u64::from(state) << 32 | u64::from(self.to_bits())
    }
    fn unpack(packed: u64) -> (Self, u16) {
        (f32::from_bits(packed as u32), (packed >> 32) as u16)
    }
}

impl Total for f64 {
    type Packed = u128;
    fn round(value: f64) -> Self {
        value
    }
    fn pack(self, state: u16) -> u128 {
        u128::from(state) << 64 | u128::from(self.to_bits())
    }
    fn unpack(packed: u128) -> (Self, u16) {
        (f64::from_bits(packed as u64), (packed >> 64) as u16)
    }
}

/// Whether an upstream total is nodata.
#[inline]
pub(crate) fn no_total(value: f64) -> bool {
    (value - f64::from(SCALAR_NODATA)).abs() < f64::from(1.0e-5f32)
}

/// What each cell adds to the total.
#[derive(Clone, Copy)]
enum Local<'a> {
    /// The row's cell width, as in TauDEM.
    Width,
    Weights(&'a [f32]),
    /// The area of the row's cell.
    Area(&'a [(f64, f64)]),
}

impl<'a> Local<'a> {
    fn new(weights: Option<&'a [f32]>) -> Self {
        weights.map_or(Self::Width, Self::Weights)
    }
}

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

/// Specific catchment area in metres from the true area of each cell:
/// `cells` has every row's cell width and height in metres
/// ([`crate::geodesic::row_cells`]). Areas are split between neighbors as in
/// [`area_dinf`], summed in Float64 and divided by the cell's width across the
/// flow. Not a TauDEM result.
pub fn try_area_dinf_geodesic(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    cells: &[(f64, f64)],
) -> Result<DualDinfArea, FlowCycle> {
    assert_eq!(cells.len(), grid.height());
    let (area, state) = totals::<f64>(grid, angles, nodata, spacing, Local::Area(cells), true);
    let mut unchecked = vec![SCALAR_NODATA; grid.cells()];
    unchecked.par_iter_mut().enumerate().for_each(|(i, out)| {
        if !no_total(area[i]) {
            *out = specific_area(area[i], angles[i], cells[i / grid.width()]);
        }
    });
    let result = DualDinfArea { unchecked, state };
    result.check_cycles(grid)?;
    Ok(result)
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
    assert!(weights.is_none_or(|w| w.len() == grid.cells()));
    let local = Local::new(weights);
    let (unchecked, state) = totals(grid, angles, nodata, spacing, local, check_contamination);
    DualDinfArea { unchecked, state }
}

/// The unchecked totals and the traversal's cell states.
fn totals<T: Total>(
    grid: Grid,
    angles: &[f32],
    nodata: f32,
    spacing: &[(f64, f64)],
    local: Local<'_>,
    check_contamination: bool,
) -> (Vec<T>, Vec<u8>) {
    assert_eq!(angles.len(), grid.cells());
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
    let mut unchecked = vec![T::round(f64::from(SCALAR_NODATA)); grid.cells()];
    while let Some(cell) = ready.pop_front() {
        let i = cell as usize;
        let mut area = T::round(0.0);
        let mut contaminated = state[i] & EDGE != 0;
        // Pull in the original E, NE, N, ... order. Each weighted addition
        // is evaluated in double, then stored back to `T` before the next.
        grid.for_neighbors(i, 1, |k, j| {
            let incoming = usize::from(OPPOSITE[k]);
            if outgoing[j] == INACTIVE || outgoing[j] & (1 << (incoming - 1)) == 0 {
                return;
            }
            let upstream: f64 = unchecked[j].into();
            if no_total(upstream) {
                contaminated = true;
            } else {
                contaminated |= state[j] & EDGE != 0;
                let p = params(j / grid.width()).proportion(angles[j], incoming);
                area = T::round(area.into() + p * upstream);
            }
        });
        // Rounding a Float64 sum of two Float32 values to Float32 gives the
        // same result as adding them in Float32.
        let own = match local {
            Local::Width => params(i / grid.width()).width,
            Local::Weights(w) => f64::from(w[i]),
            Local::Area(cells) => {
                let (dx, dy) = cells[i / grid.width()];
                dx * dy
            }
        };
        unchecked[i] = T::round(area.into() + own);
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
    (unchecked, state)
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

    /// Every cell's area reaches the cells whose flow ends or leaves the grid.
    #[test]
    fn true_areas_are_conserved() {
        let grid = Grid::new(40, 60).unwrap();
        let transform = [-90.0, 0.1, 0.0, 48.0, 0.0, -0.1];
        let cells = crate::geodesic::row_cells(transform, 60).unwrap();
        // Angles between south-west and south-east cannot form a cycle.
        let angles: Vec<f32> = (0..grid.cells())
            .map(|i| 4.0 + ((i * 7919) % 1000) as f32 * 0.0014)
            .collect();
        let local = Local::Area(&cells);
        let (area, _) = totals::<f64>(grid, &angles, -9999.0, &cells, local, false);
        let mut left = 0.0;
        for (i, &area) in area.iter().enumerate() {
            let shares = Fractions::new(cells[i / 40]);
            let inside: f64 = (1..9)
                .filter(|&k| grid.neighbor(i, i % 40, k).is_some())
                .map(|k| shares.proportion(angles[i], k))
                .sum();
            left += area * (1.0 - inside);
        }
        let total: f64 = cells.iter().map(|(dx, dy)| 40.0 * dx * dy).sum();
        assert!((left / total - 1.0).abs() < 1.0e-12, "{left} {total}");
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
