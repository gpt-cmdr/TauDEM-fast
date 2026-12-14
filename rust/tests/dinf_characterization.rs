// SPDX-License-Identifier: GPL-3.0-only
//! D-infinity contributing area is not conserved, in TauDEM and here.
//!
//! These tests record the behaviour; they are not a statement that it is
//! right. Changing any value below changes `areadinf` output relative to C++
//! TauDEM and needs a parity run. See `docs/upstream-behavior.md`.
//!
//! Two things lose area:
//!
//! * a share below 1e-5 of a cell's flow is dropped and the other share is not
//!   rescaled (`prop` in `src/commonLib.cpp`);
//! * angles are stored as Float32 and compared with Float64 neighbour
//!   azimuths, so flow along a neighbour direction can pass on slightly less
//!   than all of it, and the Float32 sum then rounds down.

use taudem_fast::{ANGLE_NODATA, Grid, area_dinf, dinf_flow};

const DX: [isize; 8] = [1, 1, 0, -1, -1, -1, 0, 1];
const DY: [isize; 8] = [0, -1, -1, -1, 0, 1, 1, 1];
const NAMES: [&str; 8] = ["E", "NE", "N", "NW", "W", "SW", "S", "SE"];

/// Area at the end of a straight path. Exact area equals the path length.
/// Cardinal order is E, N, W, S; diagonal order is NE, NW, SW, SE.
const CARDINAL_10K: [f32; 4] = [10_000.0, 9_996.326, 9_994.52, 10_000.0];
const CARDINAL_100K: [f32; 4] = [100_000.0, 99_609.25, 99_493.53, 100_000.0];
const DIAGONAL_2K: [f32; 4] = [2_000.0, 2_000.0, 1_999.839_4, 1_999.620_1];
/// 10,000 cells of flow 0.9e-5 of a facet away from east.
const NEAR_RAY_10K: f32 = 9_563.224;

/// A plane falling towards neighbour `direction`, `length` interior cells long
/// in that direction. Returns the specific catchment area, with unit cells, at
/// the downstream end of one straight flow path, and that path's angle.
fn straight_path(direction: usize, length: usize) -> (f32, f32) {
    let (dx, dy) = (DX[direction], DY[direction]);
    let width = if dx == 0 { 3 } else { length + 2 };
    let height = if dy == 0 { 3 } else { length + 2 };
    let grid = Grid::new(width, height).unwrap();
    let z: Vec<f32> = (0..grid.cells())
        .map(|i| {
            let (x, y) = ((i % width) as isize, (i / width) as isize);
            (1_000_000 - (dx * x + dy * y)) as f32
        })
        .collect();
    let spacing = [(1.0, 1.0)];
    let angle = dinf_flow(grid, z, -9999.0, &spacing, false).angle;
    let area = area_dinf(grid, &angle, ANGLE_NODATA, &spacing, None, false);

    let end = |step: isize| if step > 0 { length } else { 1 };
    let end = end(dy) * width + end(dx);
    for k in 0..length {
        let i = (end as isize - k as isize * (dy * width as isize + dx)) as usize;
        assert_eq!(angle[i], angle[end], "{} path angle", NAMES[direction]);
    }
    (area[end], angle[end])
}

/// Four directions keep every cell; four lose area, more on longer paths.
#[test]
fn straight_paths_lose_area_in_four_directions() {
    let cardinal = [0, 2, 4, 6];
    let diagonal = [1, 3, 5, 7];
    for direction in cardinal {
        for (length, expected) in [
            (10_000, CARDINAL_10K[direction / 2]),
            (100_000, CARDINAL_100K[direction / 2]),
        ] {
            let (area, _) = straight_path(direction, length);
            assert_eq!(area, expected, "{} over {length}", NAMES[direction]);
        }
    }
    for direction in diagonal {
        let (area, _) = straight_path(direction, 2_000);
        assert_eq!(area, DIAGONAL_2K[direction / 2], "{}", NAMES[direction]);
    }
}

/// One cell's flow at `angle` radians (just north of east), and the shares its
/// east and north-east neighbours receive.
fn shares(angle: f32) -> (f32, f32) {
    let grid = Grid::new(5, 5).unwrap();
    let source = 2 * 5 + 2;
    // A negative angle other than nodata is a valid cell that drains nowhere.
    let mut angles = vec![-1.0; grid.cells()];
    angles[source] = angle;
    let mut weights = vec![0.0; grid.cells()];
    weights[source] = (1 << 20) as f32;
    let area = area_dinf(
        grid,
        &angles,
        ANGLE_NODATA,
        &[(1.0, 1.0)],
        Some(&weights),
        false,
    );
    (area[source + 1], area[source + 1 - 5])
}

#[test]
fn a_share_below_1e_5_is_dropped_without_rescaling() {
    let quarter = std::f64::consts::FRAC_PI_4;
    let total = (1 << 20) as f32;

    // Above the cutoff both neighbours get a share and nothing is lost.
    let (east, north_east) = shares((2.0e-5 * quarter) as f32);
    assert!(north_east > 20.9 && north_east < 21.0, "{north_east}");
    assert!((east + north_east - total).abs() <= 0.125);

    // Below it the north-east share vanishes and east does not get it back.
    let (east, north_east) = shares((0.9e-5 * quarter) as f32);
    assert_eq!(north_east, 0.0);
    assert!((total - east - 9.4375).abs() <= 0.125, "{}", total - east);
}

/// Repeated along a path, a dropped share compounds: after `n` cells the area
/// is `(1 - (1 - share)^n) / share` rather than `n`.
#[test]
fn dropped_shares_compound_along_a_path() {
    let length = 10_000;
    let grid = Grid::new(length + 2, 3).unwrap();
    let share = 0.9e-5;
    let angle = (share * std::f64::consts::FRAC_PI_4) as f32;
    let mut angles = vec![ANGLE_NODATA; grid.cells()];
    angles[length + 3..2 * length + 3].fill(angle);
    let area = area_dinf(grid, &angles, ANGLE_NODATA, &[(1.0, 1.0)], None, false);
    let end = area[2 * length + 2];
    assert_eq!(end, NEAR_RAY_10K);
    let ideal = (1.0 - (1.0 - share).powi(length as i32)) / share;
    assert!(
        (f64::from(end) / ideal - 1.0).abs() < 2.0e-3,
        "{end} {ideal}"
    );
}
