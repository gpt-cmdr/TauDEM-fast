// SPDX-License-Identifier: GPL-3.0-only
//! True WGS84 cell areas on geographic grids, for `--geodesic-area`.
//!
//! C++ TauDEM has no such mode. Its AreaDinf adds one cell width per cell and
//! its StreamNet gives every cell the area of the grid's middle row. Both are
//! exact for square projected cells only. See `docs/upstream-behavior.md`.

use crate::streamnet::geographic_length;
use crate::{Grid, dinf::PI};

/// Cell width and height in metres of each row, at the latitude of the row's
/// centre. The grid is in degrees and must be north-up.
///
/// The product is the cell's area on the WGS84 ellipsoid. The error of taking
/// it at the centre is below 2e-5 for cells of 1 degree and falls with the
/// square of the cell size. TauDEM's own row sizes are those of one row
/// further south.
pub fn row_cells(transform: [f64; 6], height: usize) -> Result<Vec<(f64, f64)>, String> {
    let [_, dx, skew_x, top, skew_y, dy] = transform;
    if skew_x != 0.0 || skew_y != 0.0 || dx.is_nan() || dx <= 0.0 || dy.is_nan() || dy >= 0.0 {
        return Err("true cell areas need a north-up grid without rotation".into());
    }
    (0..height)
        .map(|row| {
            let latitude = top + (row as f64 + 0.5) * dy;
            if latitude.abs() < 90.0 {
                Ok(geographic_length(dx, -dy, latitude))
            } else {
                Err(format!("row {row} is at latitude {latitude}, past a pole"))
            }
        })
        .collect()
}

/// Contributing area in square metres divided by the cell's width across the
/// flow: its east-west size for flow to the north or south, its north-south
/// size for flow to the east or west, and the ellipse through both between
/// them. On square cells this is the cell width, as in TauDEM. A cell without
/// a flow direction uses its east-west size.
pub(crate) fn specific_area(area: f64, angle: f32, (dx, dy): (f64, f64)) -> f32 {
    let angle = f64::from(angle);
    let width = if (0.0..=2.0 * PI + 1.0e-6).contains(&angle) {
        (dx * angle.sin()).hypot(dy * angle.cos())
    } else {
        dx
    };
    (area / width) as f32
}

/// The cells and the area draining through each cell along D8 directions, the
/// cell included, as AreaD8 without edge checking counts them. `cells` has one
/// width and height per row. Cells without a code 0-8 and cells on a cycle
/// have no meaningful value.
pub fn upstream_d8(grid: Grid, direction: &[u8], cells: &[(f64, f64)]) -> (Vec<u32>, Vec<f64>) {
    assert_eq!(direction.len(), grid.cells());
    assert_eq!(cells.len(), grid.height());
    let width = grid.width();
    let downstream = |i: usize| match direction[i] {
        k @ 1..=8 => grid
            .neighbor(i, i % width, k.into())
            .filter(|&j| direction[j] <= 8),
        _ => None,
    };
    const VISITED: u8 = u8::MAX;
    let mut waiting = vec![0u8; grid.cells()];
    for i in 0..grid.cells() {
        if let Some(j) = downstream(i) {
            waiting[j] += 1;
        }
    }
    let mut count = vec![1u32; grid.cells()];
    let mut area: Vec<f64> = cells
        .iter()
        .flat_map(|&(dx, dy)| std::iter::repeat_n(dx * dy, width))
        .collect();
    for start in 0..grid.cells() {
        let mut i = start;
        // Follow the path until a cell that still waits for another inflow.
        while waiting[i] == 0 {
            waiting[i] = VISITED;
            let Some(j) = downstream(i) else { break };
            count[j] += count[i];
            area[j] += area[i];
            waiting[j] -= 1;
            i = j;
        }
    }
    (count, area)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Area of one cell from the closed form for a zone of the ellipsoid.
    fn zone(dlon: f64, south: f64, north: f64) -> f64 {
        let (a, b) = (6_378_137.0f64, 6_356_752.314f64);
        let e = (1.0 - (b / a).powi(2)).sqrt();
        let q = |latitude: f64| {
            let s = latitude.to_radians().sin();
            s / (1.0 - (e * s).powi(2)) + (e * s).atanh() / e
        };
        dlon.to_radians() * b * b / 2.0 * (q(north) - q(south))
    }

    #[test]
    fn row_areas_match_the_closed_form() {
        for (size, limit) in [(1.0, 2.0e-5), (0.1, 2.0e-7), (0.01, 1.0e-8)] {
            let height = (170.0 / size) as usize;
            let cells = row_cells([10.0, size, 0.0, 85.0, 0.0, -size], height).unwrap();
            for (row, (dx, dy)) in cells.into_iter().enumerate() {
                let north = 85.0 - row as f64 * size;
                let exact = zone(size, north - size, north);
                let error = dx * dy / exact - 1.0;
                assert!(error.abs() < limit, "{size} {north}: {error}");
            }
        }
    }

    #[test]
    fn unusable_grids_are_refused() {
        for transform in [
            [0.0, 1.0, 0.1, 45.0, 0.0, -1.0],
            [0.0, 1.0, 0.0, 45.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 91.0, 0.0, -1.0],
            [0.0, 1.0, 0.0, f64::NAN, 0.0, -1.0],
        ] {
            assert!(row_cells(transform, 3).is_err(), "{transform:?}");
        }
        assert!(row_cells([0.0, 1.0, 0.0, 90.0, 0.0, -1.0], 180).is_ok());
    }

    #[test]
    fn width_across_the_flow() {
        let cell = (3.0, 4.0);
        for (quarter, width) in [(0.0, 4.0), (1.0, 3.0), (2.0, 4.0), (3.0, 3.0), (4.0, 4.0)] {
            let angle = (quarter * PI / 2.0) as f32;
            assert_eq!(specific_area(12.0, angle, cell), (12.0 / width) as f32);
        }
        assert_eq!(specific_area(12.0, -1.0, cell), 4.0);
        for step in 0..=628 {
            assert_eq!(specific_area(50.0, step as f32 * 0.01, (5.0, 5.0)), 10.0);
        }
    }
}
