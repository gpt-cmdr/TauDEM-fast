// SPDX-License-Identifier: GPL-3.0-only
//! Tiled DinfDistDown against the in-memory traversal: every `-m` method,
//! with and without the edge check and weights, on many tile shapes and
//! thread counts, bit for bit; and the same flow-cycle error.

use std::f64::consts::{FRAC_PI_8, PI};

use taudem_fast::distdown::{
    DISTANCE_NODATA, DistDownInput, Distance, Statistic, try_dinf_dist_down,
};
use taudem_fast::distdown_tiled::try_dinf_dist_down_tiled;
use taudem_fast::tiling::CacheConfig;
use taudem_fast::{ANGLE_NODATA, FEL_NODATA, FlowCycle, Grid, dinf_flow, pit_remove};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    fn below(&mut self, n: u64) -> u64 {
        (self.next() * n as f64) as u64 % n
    }
}

struct Terrain {
    name: &'static str,
    grid: Grid,
    angles: Vec<f32>,
    angle_nodata: f32,
    z: Vec<f32>,
    streams: Vec<f32>,
    weights: Vec<f32>,
    spacing: Vec<(f64, f64)>,
}

/// Sprinkles the samples the kernel treats specially: nodata, NaN and
/// negative angles (none of which has a receiver, so no cycle forms), NaN stream samples, elevation and weight nodata.
fn sprinkle(t: &mut Terrain, rng: &mut Rng) {
    for i in 0..t.grid.cells() {
        match rng.below(200) {
            0 => t.angles[i] = t.angle_nodata,
            1 => t.angles[i] = f32::NAN,
            2 => t.angles[i] = -1.0,
            3 => t.streams[i] = f32::NAN,
            4 => t.z[i] = -9999.0,
            5 => t.weights[i] = -9999.0,
            _ => {}
        }
    }
}

/// D-infinity angles of a filled random DEM, as dinfflowdir gives them:
/// flats, split flow and long paths across many tiles. Streams on whole
/// rows and columns, so some lie on tile borders.
fn flowdir_terrain(width: usize, height: usize, seed: u64, spacing: Vec<(f64, f64)>) -> Terrain {
    let grid = Grid::new(width, height).unwrap();
    let mut rng = Rng(seed);
    let n = grid.cells();
    let mut z: Vec<f32> = (0..n)
        .map(|i| {
            let (x, y) = ((i % width) as f64, (i / width) as f64);
            let valley = (x - width as f64 / 2.0 + 8.0 * (y / 9.0).sin()).abs();
            if rng.below(400) == 0 {
                -9999.0
            } else {
                (0.2 * valley + 0.05 * y + (rng.below(4) as f64) * 0.5).round() as f32
            }
        })
        .collect();
    pit_remove(grid, &mut z, -9999.0, false, None);
    let angles = dinf_flow(grid, z.clone(), FEL_NODATA, &spacing, false).angle;
    let streams = (0..n)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            f32::from(x == 16 || y == 32 || y + 1 == height || rng.below(80) == 0)
        })
        .collect();
    let weights = (0..n).map(|_| (0.5 + 3.0 * rng.next()) as f32).collect();
    let mut t = Terrain {
        name: "flowdir",
        grid,
        angles,
        angle_nodata: ANGLE_NODATA,
        z,
        streams,
        weights,
        spacing,
    };
    sprinkle(&mut t, &mut rng);
    t
}

/// One path that snakes east and west across the whole grid, turning south
/// at each end, with side flows splitting into it, and a stream at its end:
/// each tile is entered and left many times.
fn serpentine(width: usize, height: usize, seed: u64) -> Terrain {
    let grid = Grid::new(width, height).unwrap();
    let mut rng = Rng(seed);
    let n = grid.cells();
    let mut angles = vec![0.0f32; n];
    let mut z = vec![0.0f32; n];
    let mut streams = vec![0.0f32; n];
    for i in 0..n {
        let (x, y) = (i % width, i / width);
        let east = y % 2 == 0;
        let at_turn = if east { x + 1 == width } else { x == 0 };
        // Position along the path, counted from the outlet.
        let along = y * width + if east { x } else { width - 1 - x };
        z[i] = (n - along) as f32 * 0.01 + rng.below(3) as f32 * 0.001;
        let base = if at_turn {
            1.5 * PI
        } else if east {
            0.0
        } else {
            PI
        };
        // A third of the cells split part of their flow south (a cycle-free
        // choice: south always leads further along the path).
        let split = if at_turn || y + 1 == height || rng.below(3) != 0 {
            0.0
        } else if east {
            -FRAC_PI_8
        } else {
            FRAC_PI_8
        };
        let a = base + split;
        angles[i] = (if a < 0.0 { a + 2.0 * PI } else { a }) as f32;
    }
    // The path ends at the turn of the last row.
    let last = height - 1;
    streams[last * width + if last.is_multiple_of(2) { width - 1 } else { 0 }] = 1.0;
    let weights = (0..n).map(|_| (0.5 + rng.next()) as f32).collect();
    Terrain {
        name: "serpentine",
        grid,
        angles,
        angle_nodata: -9999.0,
        z,
        streams,
        weights,
        spacing: vec![(10.0, 7.5)],
    }
}

/// Random angles between south-west and south-east: no cycles, many split
/// flows and flats, scattered streams.
fn southward(width: usize, height: usize, seed: u64) -> Terrain {
    let grid = Grid::new(width, height).unwrap();
    let mut rng = Rng(seed);
    let n = grid.cells();
    let mut t = Terrain {
        name: "southward",
        grid,
        angles: (0..n)
            .map(|_| {
                if rng.below(5) == 0 {
                    (1.5 * PI) as f32
                } else {
                    (1.25 * PI + 0.5 * PI * rng.next()) as f32
                }
            })
            .collect(),
        angle_nodata: -9999.0,
        z: (0..n)
            .map(|i| {
                let row = i / width;
                let base = (height - row) as f64 * if row.is_multiple_of(4) { 0.0 } else { 0.5 };
                (base + rng.next() * 0.25) as f32
            })
            .collect(),
        streams: (0..n)
            .map(|i| f32::from(i / width + 1 == height || rng.below(33) == 0))
            .collect(),
        weights: (0..n).map(|_| (1.0 + 4.0 * rng.next()) as f32).collect(),
        spacing: (0..height).map(|r| (10.0 + r as f64 * 0.01, 7.5)).collect(),
    };
    sprinkle(&mut t, &mut rng);
    t
}

const DISTANCES: [Distance; 4] = [
    Distance::Horizontal,
    Distance::Vertical,
    Distance::Pythagoras,
    Distance::Surface,
];
const STATISTICS: [Statistic; 3] = [Statistic::Average, Statistic::Maximum, Statistic::Minimum];

fn input<'a>(
    t: &'a Terrain,
    distance: Distance,
    statistic: Statistic,
    check: bool,
    weighted: bool,
) -> DistDownInput<'a> {
    DistDownInput {
        grid: t.grid,
        angles: &t.angles,
        angle_nodata: t.angle_nodata,
        elevations: Some((&t.z, -9999.0)),
        streams: &t.streams,
        weights: weighted.then_some((&t.weights[..], -9999.0)),
        spacing: &t.spacing,
        distance,
        statistic,
        check_contamination: check,
    }
}

fn ram() -> CacheConfig {
    CacheConfig::new(1 << 30, None)
}

fn differing(a: &[f32], b: &[f32]) -> usize {
    a.iter()
        .zip(b)
        .filter(|(x, y)| x.to_bits() != y.to_bits())
        .count()
}

/// Every method, check and weighting of `t` on every tile shape, at 1 and
/// 4 threads: 0 differing bits and the same cycle error.
fn assert_tiled_matches(t: &Terrain, tiles: &[(usize, usize)]) {
    for distance in DISTANCES {
        for statistic in STATISTICS {
            for check in [true, false] {
                for weighted in [false, true] {
                    let input = input(t, distance, statistic, check, weighted);
                    let reference = try_dinf_dist_down(&input);
                    // These terrains have no cycles: compare values, not errors.
                    let values = reference.as_ref().expect("no cycle");
                    let valid = values.iter().filter(|&&v| v != DISTANCE_NODATA).count();
                    assert!(valid > t.grid.cells() / 20, "{}: {valid} valid", t.name);
                    for &(tw, th) in tiles {
                        for threads in [1, 4] {
                            let got = try_dinf_dist_down_tiled(&input, tw, th, threads, ram())
                                .expect("tiling");
                            let what = format!(
                                "{} {distance:?} {statistic:?} check={check} weights={weighted} tile={tw}x{th} threads={threads}",
                                t.name
                            );
                            match (&reference, &got) {
                                (Ok(a), Ok(b)) => {
                                    assert_eq!(differing(a, b), 0, "{what}")
                                }
                                (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err(), "{what}"),
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn tiled_matches_in_memory_on_flow_directions() {
    let t = flowdir_terrain(150, 110, 3, vec![(10.0, 10.0)]);
    assert_tiled_matches(&t, &[(7, 7), (16, 16), (64, 64), (512, 512), (1, 110)]);
}

#[test]
fn tiled_matches_in_memory_on_rectangular_cells_per_row() {
    let spacing = (0..90).map(|r| (8.0 + r as f64 * 0.05, 11.0)).collect();
    let t = flowdir_terrain(120, 90, 5, spacing);
    assert_tiled_matches(&t, &[(16, 7), (150, 1), (33, 64)]);
}

#[test]
fn tiled_matches_in_memory_on_a_serpentine_path() {
    let t = serpentine(70, 40, 9);
    assert_tiled_matches(&t, &[(7, 7), (16, 16), (64, 64), (1, 1)]);
}

#[test]
fn tiled_matches_in_memory_on_split_southward_flow() {
    let t = southward(97, 61, 7);
    assert_tiled_matches(&t, &[(7, 7), (16, 16), (64, 64), (512, 512), (97, 1)]);
}

#[test]
fn tiled_is_identical_when_tiles_spill() {
    let t = flowdir_terrain(300, 200, 11, vec![(5.0, 5.0)]);
    let scratch = std::env::temp_dir().join(format!("distdown-spill-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    for (distance, statistic) in [
        (Distance::Vertical, Statistic::Average),
        (Distance::Pythagoras, Statistic::Minimum),
    ] {
        let input = input(&t, distance, statistic, true, false);
        let reference = try_dinf_dist_down(&input).unwrap();
        for threads in [1, 3] {
            // 64 KiB of cache for 60,000 cells in up to 8 layers.
            let cache = CacheConfig::new(64 << 10, Some(scratch.clone()));
            let got = try_dinf_dist_down_tiled(&input, 32, 32, threads, cache)
                .unwrap()
                .unwrap();
            assert_eq!(differing(&reference, &got), 0, "{distance:?} {threads}");
        }
    }
    std::fs::remove_dir_all(&scratch).ok();
}

/// Random angles on multiples of pi/8, so that cycles of every shape occur,
/// within and across tiles.
fn cyclic_angles(rng: &mut Rng, cells: usize, main: u64) -> Vec<f32> {
    (0..cells)
        .map(|_| match rng.below(60) {
            0 => ANGLE_NODATA,
            1 => -1.0,
            2 => f32::NAN,
            3..=40 => (main as f64 * FRAC_PI_8) as f32,
            _ => (rng.below(16) as f64 * FRAC_PI_8) as f32,
        })
        .collect()
}

#[test]
fn tiled_reports_the_same_cycles() {
    let mut rng = Rng(29);
    let (mut cyclic, mut clean) = (0, 0);
    for case in 0..200 {
        let width = 1 + rng.below(24) as usize;
        let height = 1 + rng.below(24) as usize;
        let cells = width * height;
        let main = rng.below(16);
        let t = Terrain {
            name: "cyclic",
            grid: Grid::new(width, height).unwrap(),
            angles: cyclic_angles(&mut rng, cells, main),
            angle_nodata: ANGLE_NODATA,
            z: (0..cells).map(|_| rng.below(50) as f32).collect(),
            streams: (0..cells)
                .map(|_| match rng.below([4, 12, 1000][case % 3]) {
                    0 => 1.0,
                    1 => f32::NAN,
                    _ => 0.0,
                })
                .collect(),
            weights: vec![1.0; cells],
            spacing: vec![(1.0, 1.0)],
        };
        let distance = DISTANCES[case % 4];
        let statistic = STATISTICS[case % 3];
        let input = input(&t, distance, statistic, case % 2 == 0, false);
        let reference = try_dinf_dist_down(&input);
        for (tw, th) in [(1, 1), (2, 3), (4, 4), (5, 2)] {
            for threads in [1, 4] {
                let got = try_dinf_dist_down_tiled(&input, tw, th, threads, ram()).unwrap();
                match (&reference, &got) {
                    (Ok(a), Ok(b)) => assert_eq!(differing(a, b), 0, "case {case}"),
                    (a, b) => assert_eq!(
                        a.as_ref().err(),
                        b.as_ref().err(),
                        "case {case} tile {tw}x{th}"
                    ),
                }
            }
        }
        match reference {
            Err(_) => cyclic += 1,
            Ok(_) => clean += 1,
        }
    }
    assert!(cyclic > 50 && clean > 25, "{cyclic} {clean}");
}

/// A 2 x 2 cycle across the corner of four tiles, a basin draining into it
/// from every tile around, and the same cycle broken by a stream cell.
#[test]
fn a_cycle_across_four_tiles_is_reported_as_in_memory() {
    let (width, height) = (12, 12);
    let n = width * height;
    let east = 0.0f32;
    let south = (1.5 * PI) as f32;
    let west = PI as f32;
    let north = (0.5 * PI) as f32;
    // The cycle: (5,5) east -> (6,5) south -> (6,6) west -> (5,6) north.
    let mut angles = vec![0.0f32; n];
    for (i, angle) in angles.iter_mut().enumerate() {
        let (x, y) = (i % width, i / width);
        // Everything else drains toward the cycle.
        *angle = if x < 5 {
            east
        } else if x > 6 {
            west
        } else if y < 5 {
            south
        } else {
            north
        };
    }
    let at = |x: usize, y: usize| y * width + x;
    angles[at(5, 5)] = east;
    angles[at(6, 5)] = south;
    angles[at(6, 6)] = west;
    angles[at(5, 6)] = north;
    let mut t = Terrain {
        name: "corner cycle",
        grid: Grid::new(width, height).unwrap(),
        angles,
        angle_nodata: ANGLE_NODATA,
        z: vec![1.0; n],
        streams: vec![0.0; n],
        weights: vec![1.0; n],
        spacing: vec![(1.0, 1.0)],
    };
    let check = |t: &Terrain, expected: Option<FlowCycle>| {
        for distance in DISTANCES {
            let input = input(t, distance, Statistic::Average, true, false);
            let reference = try_dinf_dist_down(&input);
            assert_eq!(reference.as_ref().err(), expected.as_ref());
            for tile in [1, 2, 3, 6, 12] {
                for threads in [1, 4] {
                    let got = try_dinf_dist_down_tiled(&input, tile, tile, threads, ram()).unwrap();
                    match (&reference, &got) {
                        (Ok(a), Ok(b)) => assert_eq!(differing(a, b), 0, "tile {tile}"),
                        (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err(), "tile {tile}"),
                    }
                }
            }
        }
    };
    check(
        &t,
        Some(FlowCycle::DinfDistDown {
            cells: n as u64,
            first: (0, 0),
        }),
    );
    // A stream cell on the cycle: every cell reaches it.
    t.streams[at(6, 6)] = 1.0;
    check(&t, None);
}

/// A 1 x 1 raster: every method, check and weighting, for a stream cell, a
/// cell draining off the grid, and NaN and nodata angles.
#[test]
fn a_single_cell_matches_in_memory() {
    for (angle, stream) in [
        (0.0f32, 1.0f32),
        (0.0, 0.0),
        (f32::NAN, 1.0),
        (f32::NAN, 0.0),
        (ANGLE_NODATA, 1.0),
        ((0.3 * PI) as f32, 0.0),
    ] {
        let t = Terrain {
            name: "single cell",
            grid: Grid::new(1, 1).unwrap(),
            angles: vec![angle],
            angle_nodata: ANGLE_NODATA,
            z: vec![5.0],
            streams: vec![stream],
            weights: vec![2.0],
            spacing: vec![(10.0, 10.0)],
        };
        for distance in DISTANCES {
            for statistic in STATISTICS {
                for check in [true, false] {
                    for weighted in [false, true] {
                        let input = input(&t, distance, statistic, check, weighted);
                        let reference = try_dinf_dist_down(&input).expect("no cycle");
                        for threads in [1, 2] {
                            let got = try_dinf_dist_down_tiled(&input, 1, 1, threads, ram())
                                .unwrap()
                                .expect("no cycle");
                            assert_eq!(
                                differing(&reference, &got),
                                0,
                                "angle {angle} stream {stream} {distance:?} {statistic:?} {check} {weighted}"
                            );
                        }
                    }
                }
            }
        }
    }
}
