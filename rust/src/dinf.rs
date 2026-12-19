// SPDX-License-Identifier: GPL-3.0-only

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::flat_level::{Heights, encode};
use crate::{Grid, SCALAR_NODATA, missing, profile};

#[allow(clippy::approx_constant)]
pub(crate) const PI: f64 = 3.14159265359;
pub const ANGLE_NODATA: f32 = -f32::MAX;
pub(crate) const FLAT: f32 = -1.0;

// In TauDEM's facet order, starting with the east-to-northeast facet.
const CARDINAL: [usize; 8] = [1, 3, 3, 5, 5, 7, 7, 1];
const DIAGONAL: [usize; 8] = [2, 2, 4, 4, 6, 6, 8, 8];

pub struct DinfResult {
    pub angle: Vec<f32>,
    /// Slopes on the input surface, before flat routing.
    pub slope: Option<Vec<f32>>,
}

/// Computes TauDEM D-infinity angles (radians) and optionally slopes.
/// Spacing is one (width, height) pair or one per row. Elevations can be
/// reused as scratch for subsequent passes over flats.
pub fn dinf_flow(
    grid: Grid,
    mut elevations: Vec<f32>,
    nodata: f32,
    spacing: &[(f64, f64)],
    retain_slope: bool,
) -> DinfResult {
    assert_eq!(elevations.len(), grid.cells());
    assert!(spacing.len() == 1 || spacing.len() == grid.height());
    let geometry: Vec<_> = spacing.iter().copied().map(Facets::new).collect();
    let facets = |row| &geometry[if geometry.len() == 1 { 0 } else { row }];

    let steep_span = profile::span("dinf.steep");
    let mut angle = vec![ANGLE_NODATA; grid.cells()];
    let mut slope = retain_slope.then(|| vec![SCALAR_NODATA; grid.cells()]);
    let steep_row = |row: usize, angle: &mut [f32], mut slope: Option<&mut [f32]>| {
        if row == 0 || row + 1 == grid.height() {
            return;
        }
        let geometry = facets(row);
        for col in 1..grid.width() - 1 {
            let cell = row * grid.width() + col;
            let (direction, value) =
                steep_cell(grid, elevations.as_slice(), nodata, cell, geometry);
            angle[col] = direction;
            if let Some(slope) = slope.as_deref_mut() {
                slope[col] = value;
            }
        }
    };
    let rows = angle.par_chunks_mut(grid.width()).enumerate();
    if let Some(slope) = &mut slope {
        rows.zip(slope.par_chunks_mut(grid.width()))
            .for_each(|((row, angle), slope)| steep_row(row, angle, Some(slope)));
    } else {
        rows.for_each(|(row, angle)| steep_row(row, angle, None));
    }
    drop(steep_span);

    let flat_span = profile::span("dinf.flats");
    let mut flats: Vec<_> = angle
        .iter()
        .enumerate()
        .filter(|&(_, a)| *a == FLAT)
        .map(|(i, _)| i as u32)
        .collect();
    profile::count("dinf.initial_flats", flats.len() as u64);
    let mut heights = Heights::Elevations;
    while !flats.is_empty() {
        let previous = flats.len();
        resolve_flats(
            grid,
            &mut elevations,
            heights,
            &mut angle,
            &mut flats,
            facets,
        );
        heights = Heights::Levels;
        if flats.len() == previous {
            break;
        }
    }
    drop(flat_span);
    DinfResult { angle, slope }
}

pub(crate) struct Facets {
    axes: [(f64, f64, f64); 2],
    diagonal: f64,
}

impl Facets {
    pub(crate) fn new((dx, dy): (f64, f64)) -> Self {
        Self {
            axes: [(dx, dy, dy.atan2(dx)), (dy, dx, dx.atan2(dy))],
            diagonal: (dx * dx + dy * dy).sqrt(),
        }
    }

    fn axes(&self, facet: usize) -> (f64, f64, f64) {
        self.axes[facet.div_ceil(2) % 2]
    }

    /// VSLOPE, including the separate arithmetic for a clipped diagonal.
    fn slope(&self, facet: usize, [a, b, c]: [f64; 3]) -> (f64, f64) {
        let (d1, d2, diagonal_angle) = self.axes(facet);
        let s1 = (a - b) / d1;
        let s2 = (b - c) / d2;
        let angle = if s2 == 0.0 && s1 == 0.0 {
            0.0
        } else {
            s2.atan2(s1)
        };
        if angle < 0.0 {
            (s1, 0.0)
        } else if angle > diagonal_angle {
            ((a - c) / self.diagonal, diagonal_angle)
        } else {
            ((s1 * s1 + s2 * s2).sqrt(), angle)
        }
    }
}

pub(crate) fn steep_cell(
    grid: Grid,
    elevations: &[f32],
    nodata: f32,
    cell: usize,
    geometry: &Facets,
) -> (f32, f32) {
    let z = elevations[cell];
    if missing(z, nodata) || (1..9).any(|k| missing(elevations[grid.offset(cell, k)], nodata)) {
        return (ANGLE_NODATA, SCALAR_NODATA);
    }
    let mut best = 0.0;
    let mut direction = FLAT;
    for facet in 0..8 {
        let b = elevations[grid.offset(cell, CARDINAL[facet])];
        let c = elevations[grid.offset(cell, DIAGONAL[facet])];
        if z > b || z > c {
            let (s, a) = geometry.slope(facet, [z.into(), b.into(), c.into()]);
            if s > best {
                best = s;
                direction = azimuth(facet, a);
            }
        }
    }
    (direction, best as f32)
}

#[inline]
fn azimuth(facet: usize, angle: f64) -> f32 {
    let cardinal = facet.div_ceil(2) as f64 * (PI / 2.0);
    let sign = if facet.is_multiple_of(2) { 1.0 } else { -1.0 };
    (cardinal + sign * angle) as f32
}

pub(crate) fn crosses(grid: Grid, angle: &[f32], i: usize, k: usize) -> bool {
    let (a, ac, b, bc) = match k {
        2 => (1, 4.0, 3, 8.0),
        4 => (3, 6.0, 5, 2.0),
        6 => (7, 4.0, 5, 8.0),
        8 => (1, 6.0, 7, 2.0),
        _ => return false,
    };
    // C++ dontCross compares the stored radians directly to D8 codes.
    angle[grid.offset(i, a)] == ac || angle[grid.offset(i, b)] == bc
}

pub(crate) fn flat_seeds(
    grid: Grid,
    z: &[f32],
    heights: Heights,
    angle: &[f32],
    i: usize,
) -> (u32, u32) {
    let (mut drain, mut default, mut higher) = (false, false, false);
    for k in 1..9 {
        let j = grid.offset(i, k);
        let delta = heights.value(z[i]) - heights.value(z[j]);
        higher |= delta < 0.0;
        if angle[j] != FLAT && !crosses(grid, angle, i, k) {
            drain |= angle[j] >= 0.0 && delta >= 0.0;
            default |= delta == 0.0;
        }
    }
    let fall = if drain { 1 } else { 2 * u32::from(default) };
    (fall, u32::from(higher))
}

/// Each of the two increment fields is a multi-source BFS. Level-2 fall
/// seeds (equal neighbors outside the work list) are queued after level 1.
fn spread(
    grid: Grid,
    angle: &[f32],
    levels: &mut [u32],
    mut queue: VecDeque<u32>,
    can_step: impl Fn(usize, usize, usize) -> bool,
) -> u32 {
    let mut last = 0;
    while let Some(i) = queue.pop_front() {
        let i = i as usize;
        last = levels[i];
        for k in 1..9 {
            let j = grid.offset(i, k);
            if levels[j] == 0 && angle[j] == FLAT && can_step(i, j, k) {
                levels[j] = last + 1;
                queue.push_back(j as u32);
            }
        }
    }
    last
}

fn resolve_flats<'a>(
    grid: Grid,
    elevations: &mut [f32],
    heights: Heights,
    angle: &mut [f32],
    flats: &mut Vec<u32>,
    facets: impl Fn(usize) -> &'a Facets,
) {
    let mut fall = vec![0u32; grid.cells()];
    let mut rise = vec![0u32; grid.cells()];
    let (mut drains, mut default_level, mut higher) =
        (VecDeque::new(), Vec::new(), VecDeque::new());
    for &i in flats.iter() {
        let cell = i as usize;
        let (f, r) = flat_seeds(grid, elevations, heights, angle, cell);
        fall[cell] = f;
        rise[cell] = r;
        if f == 1 {
            drains.push_back(i);
        } else if f == 2 {
            default_level.push(i);
        }
        if r != 0 {
            higher.push_back(i);
        }
    }
    drains.extend(default_level);
    let last_fall = spread(grid, angle, &mut fall, drains, |i, j, k| {
        elevations[i] == elevations[j] && !crosses(grid, angle, i, k)
    });
    // Stall-marked pits are still members of this pass's rise search.
    let last_rise = spread(grid, angle, &mut rise, higher, |_, _, _| true);
    let stalled = last_fall.max(1) + 2;
    for &i in flats.iter() {
        let i = i as usize;
        if fall[i] == 0 {
            fall[i] = stalled;
            angle[i] = ANGLE_NODATA;
        }
    }

    let level = |i: usize| surface(fall[i], rise[i], last_rise);
    flats.retain(|&i| {
        let i = i as usize;
        let geometry = facets(i / grid.width());
        if let Some(direction) = route_flat(grid, i, elevations, heights, &rise, level, geometry) {
            angle[i] = direction;
        }
        angle[i] == FLAT
    });
    if !flats.is_empty() {
        for (i, z) in elevations.iter_mut().enumerate() {
            *z = encode(level(i));
        }
    }
}

/// TauDEM's combined increment level of one cell.
#[inline]
pub(crate) fn surface(fall: u32, rise: u32, last_rise: u32) -> i64 {
    let level = i64::from(fall.max(1));
    if rise == 0 {
        level
    } else {
        level + i64::from(last_rise) + 2 - i64::from(rise)
    }
}

/// Flat SET2. The rise field plays the role of C++ dn (marked iff nonzero).
pub(crate) fn route_flat(
    grid: Grid,
    i: usize,
    elevations: &[f32],
    heights: Heights,
    rise: &[u32],
    level: impl Fn(usize) -> i64,
    geometry: &Facets,
) -> Option<f32> {
    let level = |i| level(i) as f64;
    let mut best = 0.0;
    let mut direction = None;
    let mut diagonal_outlet = false;
    let a = elevations[i];
    let a1 = level(i);
    for facet in 0..8 {
        let j = grid.offset(i, CARDINAL[facet]);
        let k = grid.offset(i, DIAGONAL[facet]);
        let (b, c) = (elevations[j], elevations[k]);
        let panel = match (rise[j] > 0, rise[k] > 0) {
            (false, false) => {
                let (s, local_angle) = geometry.slope(facet, [a, b, c].map(|z| heights.value(z)));
                if s >= 0.0 {
                    if b <= a {
                        direction = Some(azimuth(facet, local_angle));
                        break;
                    }
                    if !diagonal_outlet {
                        diagonal_outlet = true;
                        direction = Some(azimuth(facet, local_angle));
                    }
                }
                continue;
            }
            (false, true) => {
                if a >= b {
                    direction = Some(azimuth(facet, 0.0));
                    break;
                }
                let c1 = level(k);
                [a1, a1.max(c1), c1]
            }
            (true, false) => {
                if a >= c {
                    if !diagonal_outlet {
                        diagonal_outlet = true;
                        direction = Some(azimuth(facet, geometry.axes(facet).2));
                    }
                    continue;
                }
                let b1 = level(j);
                [a1, b1, a1.max(b1)]
            }
            (true, true) => [a1, level(j), level(k)],
        };
        // A selected diagonal outlet does not update `best` in C++.
        let (s, local_angle) = geometry.slope(facet, panel);
        if s > best {
            best = s;
            direction = Some(azimuth(facet, local_angle));
        }
    }
    direction.filter(|&a| a >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pit_angle_and_pre_routing_slope_have_different_masks() {
        let grid = Grid::new(5, 5).unwrap();
        let mut elevations = vec![2.0; grid.cells()];
        let center = 12;
        elevations[center] = 1.0;
        let flow = dinf_flow(grid, elevations, -9999.0, &[(1.0, 1.0)], true);
        assert_eq!(flow.angle[center], ANGLE_NODATA);
        assert_eq!(flow.slope.unwrap()[center], 0.0);
    }

    /// Runs the first flat pass, raises every cell still unresolved and its
    /// flat by `lift` levels, as if it lay that much farther from its outlet,
    /// and finishes the remaining passes.
    fn routed_with_lift(grid: Grid, fel: &[f32], lift: i64) -> (Vec<f32>, usize) {
        let facets = Facets::new((1.0, 1.0));
        let mut z = fel.to_vec();
        let mut angle = vec![ANGLE_NODATA; grid.cells()];
        for y in 1..grid.height() - 1 {
            for x in 1..grid.width() - 1 {
                let i = y * grid.width() + x;
                angle[i] = steep_cell(grid, fel, -9999.0, i, &facets).0;
            }
        }
        let mut flats: Vec<u32> = (0..grid.cells() as u32)
            .filter(|&i| angle[i as usize] == FLAT)
            .collect();
        let mut heights = Heights::Elevations;
        let mut passes = 0;
        while !flats.is_empty() {
            let before = flats.len();
            resolve_flats(grid, &mut z, heights, &mut angle, &mut flats, |_| &facets);
            heights = Heights::Levels;
            passes += 1;
            if flats.len() == before {
                break;
            }
            if passes == 1 {
                for z in &mut z {
                    let level = heights.value(*z) as i64;
                    if level > 1 {
                        *z = encode(level + lift);
                    }
                }
            }
        }
        (angle, passes)
    }

    #[test]
    fn flat_passes_stay_exact_above_two_to_the_24() {
        let (w, h) = (61, 47);
        let grid = Grid::new(w, h).unwrap();
        let mut fel = vec![9.0f32; w * h];
        for y in 1..h - 1 {
            for x in 1..w - 1 {
                let block = (x * 7 + y * 13 + x * y) % 23 == 0;
                fel[y * w + x] = if block { 9.0 } else { 5.0 };
            }
        }
        fel[w] = 1.0;
        let spacing = [(1.0, 1.0)];
        let (expected, passes) = routed_with_lift(grid, &fel, 0);
        assert!(passes > 1, "{passes} passes");
        let flow = dinf_flow(grid, fel.clone(), -9999.0, &spacing, false);
        assert_eq!(expected, flow.angle);
        for lift in [1 << 24, (1 << 24) + 1, 1 << 25, 1 << 30] {
            let (got, _) = routed_with_lift(grid, &fel, lift);
            let area = crate::try_area_dinf(grid, &got, ANGLE_NODATA, &spacing, None, false);
            assert_eq!(area.err(), None, "lift {lift}");
            assert!(got == expected, "lift {lift} changed the angles");
        }
    }
}
