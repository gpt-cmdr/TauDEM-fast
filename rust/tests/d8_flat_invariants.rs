// SPDX-License-Identifier: GPL-3.0-only
//! Invariants of PitRemove -> D8FlowDir -> AreaD8 on flat-heavy terrain.
//!
//! AreaD8 never releases a cell that is on, or downstream of, a routing
//! cycle: it stays nodata and nothing reports an error. TauDEM's flat routing
//! can also mark a cell it cannot drain as nodata. Neither may happen on a
//! pit-filled DEM, so this checks, on random plateaus, terraces, saddles and
//! corridors:
//!
//! 1. every cell with a complete 3x3 neighbourhood gets a direction 1 to 8,
//!    and every other cell is nodata;
//! 2. the directions contain no cycle;
//! 3. every routed cell gets an area, and the areas leaving the routed set add
//!    up to the number of routed cells;
//! 4. edge-checked AreaD8 is nodata only where it flags contamination.
//!
//! `TAUDEM_INVARIANT_TRIALS` sets the number of random DEMs (default 4000).

use taudem_fast::{
    DIRECTION_NODATA, FEL_NODATA, Grid, SCALAR_NODATA, area_d8, area_d8_dual, d8_flow, d8_steep,
    pit_remove,
};

const DX: [isize; 9] = [0, 1, 1, 0, -1, -1, -1, 0, 1];
const DY: [isize; 9] = [0, 0, -1, -1, -1, 0, 1, 1, 1];
const ND: f32 = -9999.0;
const KINDS: [&str; 6] = [
    "noise", "plateau", "terraces", "saddle", "corridor", "holes",
];

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }
}

fn dem(rng: &mut Rng, kind: &str, width: usize, height: usize) -> Vec<f32> {
    let mut z = vec![0.0f32; width * height];
    match kind {
        "noise" => {
            let top = [2, 3, 4, 6][rng.below(4)];
            z.iter_mut().for_each(|v| *v = rng.below(top) as f32);
        }
        // A level surface with higher blocks and a few low cells.
        "plateau" | "holes" => {
            let (high, low) = ([10, 20, 35, 50][rng.below(4)], [0, 2, 6][rng.below(3)]);
            for v in &mut z {
                let r = rng.below(100);
                *v = if r < high {
                    (6 + rng.below(4)) as f32
                } else if r < high + low {
                    rng.below(5) as f32
                } else {
                    5.0
                };
            }
            if kind == "holes" {
                for v in &mut z {
                    if rng.percent(4) {
                        *v = ND;
                    }
                }
            }
        }
        "terraces" => {
            for (i, v) in z.iter_mut().enumerate() {
                let bump = if rng.percent(25) { rng.below(4) } else { 0 };
                *v = (i % width / 3 + bump) as f32;
            }
        }
        // Two ridges and two valleys meeting on a level centre.
        "saddle" => {
            let step = 1 + rng.below(4) as isize;
            for (i, v) in z.iter_mut().enumerate() {
                let x = (i % width) as isize - width as isize / 2;
                let y = (i / width) as isize - height as isize / 2;
                *v = ((x * x - y * y) / (step * step * 2)) as f32;
                if rng.percent(5) {
                    *v += 1.0;
                }
            }
        }
        // A level serpentine channel between walls, with random breaches that
        // open diagonal-only passages, and at most one low outlet.
        "corridor" => {
            for (i, v) in z.iter_mut().enumerate() {
                let (x, y) = (i % width, i / width);
                let gap = if (y / 2).is_multiple_of(2) {
                    width.saturating_sub(2)
                } else {
                    1
                };
                let wall = y.is_multiple_of(2) && x != gap;
                *v = if wall != rng.percent(7) { 9.0 } else { 5.0 };
            }
            if rng.percent(80) {
                z[width + rng.below(width)] = 1.0;
            }
        }
        _ => unreachable!(),
    }
    z
}

/// Checks the four invariants and returns the number of flat cells routed.
fn check(
    width: usize,
    height: usize,
    z: &[f32],
    four_way: bool,
    spacing: (f64, f64),
    label: &str,
) -> usize {
    let grid = Grid::new(width, height).unwrap();
    let mut fel = z.to_vec();
    pit_remove(grid, &mut fel, ND, four_way, None);
    let flats = d8_steep(grid, &fel, FEL_NODATA, &[spacing]).flat_cells();
    let direction = d8_flow(grid, &fel, FEL_NODATA, &[spacing], false).direction;
    let at = |i: usize| (i % width, i / width);
    let next = |i: usize, k: u8| {
        let (x, y) = at(i);
        let x = x.checked_add_signed(DX[k as usize]).unwrap();
        let y = y.checked_add_signed(DY[k as usize]).unwrap();
        y * width + x
    };
    let routed = |i: usize| (1..=8).contains(&direction[i]);

    for (i, &d) in direction.iter().enumerate() {
        let (x, y) = at(i);
        let complete = x > 0
            && y > 0
            && x + 1 < width
            && y + 1 < height
            && (y - 1..=y + 1).all(|v| (x - 1..=x + 1).all(|u| fel[v * width + u] != FEL_NODATA));
        if complete {
            assert!(
                routed(i),
                "{label}: cell {:?} has data on all sides but direction {d}",
                at(i)
            );
        } else {
            assert_eq!(d, DIRECTION_NODATA, "{label}: cell {:?}", at(i));
        }
    }

    // 0 unvisited, 1 on the current path, 2 known to leave the routed set.
    let mut colour = vec![0u8; direction.len()];
    for start in 0..direction.len() {
        let mut path = Vec::new();
        let mut i = start;
        while routed(i) && colour[i] == 0 {
            colour[i] = 1;
            path.push(i);
            i = next(i, direction[i]);
        }
        assert_ne!(colour[i], 1, "{label}: routing cycle through {:?}", at(i));
        path.into_iter().for_each(|i| colour[i] = 2);
    }

    let area = area_d8(grid, &direction, false);
    let mut cells = 0u64;
    let mut leaving = 0.0f64;
    for (i, &a) in area.iter().enumerate() {
        if !routed(i) {
            assert_eq!(a, SCALAR_NODATA, "{label}: unrouted cell {:?}", at(i));
            continue;
        }
        cells += 1;
        assert!(a >= 1.0, "{label}: silent nodata area at {:?}", at(i));
        if !routed(next(i, direction[i])) {
            leaving += f64::from(a);
        }
    }
    assert_eq!(leaving, cells as f64, "{label}: area not conserved");

    let dual = area_d8_dual(grid, &direction);
    for (i, &a) in dual.unchecked.iter().enumerate() {
        assert_eq!(a, area[i], "{label}: dual area at {:?}", at(i));
    }
    let contaminated: Vec<_> = (0..direction.len()).map(|i| dual.contaminated(i)).collect();
    for (i, a) in dual.into_checked().into_iter().enumerate() {
        assert_eq!(
            a == SCALAR_NODATA,
            !routed(i) || contaminated[i],
            "{label}: checked area at {:?}",
            at(i)
        );
    }
    flats
}

#[test]
fn random_flats_route_without_cycles_or_silent_nodata() {
    let trials: usize = std::env::var("TAUDEM_INVARIANT_TRIALS")
        .ok()
        .map(|v| v.parse().expect("TAUDEM_INVARIANT_TRIALS"))
        .unwrap_or(4000);
    let mut flats = [0usize; KINDS.len()];
    for trial in 0..trials {
        let kind = trial % KINDS.len();
        let mut rng = Rng(trial as u64);
        let (width, height) = (5 + rng.below(20), 5 + rng.below(20));
        let z = dem(&mut rng, KINDS[kind], width, height);
        let spacing = [(1.0, 1.0), (10.0, 10.0), (1.0, 3.0), (3.0, 1.0)][rng.below(4)];
        let four_way = rng.percent(25);
        let label = format!("{} trial {trial} {width}x{height}", KINDS[kind]);
        flats[kind] += check(width, height, &z, four_way, spacing, &label);
    }
    for (kind, count) in KINDS.iter().zip(flats) {
        assert!(count > 0 || trials < 100, "{kind} generated no flat cells");
    }
}

/// Wide enough that the breadth-first searches take their parallel paths.
#[test]
fn large_flats_route_without_cycles_or_silent_nodata() {
    let (width, height) = (701, 523);
    for (kind, name) in KINDS.iter().enumerate() {
        let mut rng = Rng(1_000_000 + kind as u64);
        let z = dem(&mut rng, name, width, height);
        check(width, height, &z, false, (1.0, 1.0), name);
    }
    // One level basin with a single low cell next to a corner.
    let mut z = vec![5.0f32; width * height];
    z[width + 1] = 1.0;
    assert!(check(width, height, &z, false, (1.0, 1.0), "level basin") > 300_000);
}
