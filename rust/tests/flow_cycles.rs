// SPDX-License-Identifier: GPL-3.0-only
//! Cycle detection in the accumulation kernels: exact counts, the same error
//! in memory and tiled, and no false alarm on TauDEM's code-0 rule or on the
//! directions the flow kernels themselves produce.

use taudem_fast::area_tiled::{AreaOptions, GridDirections, TiledAreaOptions, area_d8_tiled};
use taudem_fast::tiling::{BorderTable, TileId};
use taudem_fast::tiling::{CacheConfig, StoreOptions, TileCache, TileSpec};
use taudem_fast::{
    ANGLE_NODATA, DIRECTION_NODATA, FEL_NODATA, FlowCycle, Grid, area_d8, d8_flow, dinf_flow,
    pit_remove, try_area_d8, try_area_d8_dual, try_area_dinf, try_area_dinf_dual,
};

const DX: [isize; 9] = [0, 1, 1, 0, -1, -1, -1, 0, 1];
const DY: [isize; 9] = [0, 0, -1, -1, -1, 0, 1, 1, 1];

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

/// Cells that come back to themselves, by following each one.
fn cells_on_cycles(width: usize, p: &[u8]) -> Option<FlowCycle> {
    let height = p.len() / width;
    let next = |i: usize| {
        let k = p[i] as usize;
        if k == 0 || k > 8 {
            return None;
        }
        let x = (i % width) as isize + DX[k];
        let y = (i / width) as isize + DY[k];
        (x >= 0 && y >= 0 && x < width as isize && y < height as isize)
            .then(|| y as usize * width + x as usize)
    };
    let on: Vec<usize> = (0..p.len())
        .filter(|&start| {
            let mut i = start;
            (0..p.len()).any(|_| match next(i) {
                Some(j) => {
                    i = j;
                    i == start
                }
                None => false,
            })
        })
        .collect();
    on.first().map(|&first| FlowCycle::D8 {
        cells: on.len() as u64,
        first: (first % width, first / width),
    })
}

fn tiled_d8(width: usize, p: &[u8], tile: usize) -> Result<Vec<f32>, String> {
    let height = p.len() / width;
    let spec = TileSpec::new(width, height, tile, tile).unwrap();
    let source = GridDirections::new(width, height, p).unwrap();
    let out = std::sync::Mutex::new(vec![f32::NAN; p.len()]);
    let result = area_d8_tiled(
        &spec,
        &source,
        &TiledAreaOptions::new(AreaOptions::new(false)),
        &|_, rect, data| {
            let mut out = out.lock().unwrap();
            for (row, values) in data.chunks(rect.width).enumerate() {
                let start = (rect.y + row) * width + rect.x;
                out[start..start + rect.width].copy_from_slice(values);
            }
            Ok(())
        },
    );
    let out = out.into_inner().unwrap();
    match result {
        Ok(_) => Ok(out),
        Err(error) => {
            assert!(out.iter().all(|a| a.is_nan()), "areas delivered: {error}");
            Err(error.to_string())
        }
    }
}

#[test]
fn d8_cycles_are_counted_in_memory_and_across_tiles() {
    let mut rng = Rng(5);
    let (mut cyclic, mut clean) = (0, 0);
    for case in 0..120 {
        let width = 1 + rng.below(24) as usize;
        let height = 1 + rng.below(24) as usize;
        let main = 1 + rng.below(8);
        let p: Vec<u8> = (0..width * height)
            .map(|_| match rng.below(100) {
                0..=2 => DIRECTION_NODATA,
                3..=5 => 0,
                6 => 254,
                r if case % 2 == 0 || r > 97 => 1 + rng.below(8) as u8,
                _ => main as u8,
            })
            .collect();
        let grid = Grid::new(width, height).unwrap();
        let expected = cells_on_cycles(width, &p);
        let got = try_area_d8(grid, &p, false);
        assert_eq!(got.as_ref().err(), expected.as_ref(), "case {case}");
        assert_eq!(try_area_d8(grid, &p, true).err(), expected);
        assert_eq!(try_area_d8_dual(grid, &p).err(), expected);
        for tile in [1, 2, 3, 7, 30] {
            match (&expected, tiled_d8(width, &p, tile)) {
                (Some(cycle), Err(message)) => {
                    assert!(message.contains(&cycle.to_string()), "{message} / {cycle}");
                }
                (None, Ok(area)) => assert_eq!(&area, got.as_ref().unwrap()),
                (_, got) => panic!("case {case} tile {tile}: {expected:?} but {got:?}"),
            }
        }
        match expected {
            Some(_) => cyclic += 1,
            None => clean += 1,
        }
    }
    assert!(cyclic > 30 && clean > 15, "{cyclic} {clean}");
}

/// A cell southeast of a code 0 is never visited, as in C++ AreaD8, and
/// neither is anything downstream of it. That is not a cycle.
#[test]
fn the_code_zero_rule_is_not_a_cycle() {
    let grid = Grid::new(6, 3).unwrap();
    let mut p = [1u8; 18];
    p[0] = 0;
    let area = try_area_d8(grid, &p, false).unwrap();
    assert_eq!(area, area_d8(grid, &p, false));
    assert_eq!(area[7], -1.0);
}

fn tiled_dinf(width: usize, angles: &[f32], tile: usize) -> Result<(), String> {
    let height = angles.len() / width;
    let spec = TileSpec::new(width, height, tile, tile).unwrap();
    let cache = TileCache::new(CacheConfig::new(1 << 26, None));
    let store = cache.store::<f32>("angles", StoreOptions::default());
    let borders = BorderTable::new(spec, ANGLE_NODATA);
    for id in spec.row_major() {
        let id: TileId = id;
        let r = spec.rect(id);
        let values: Vec<f32> = (r.y..r.bottom())
            .flat_map(|y| angles[y * width + r.x..y * width + r.right()].to_vec())
            .collect();
        borders.set_from_tile(id, &values).unwrap();
        store.put_owned(id, values).unwrap();
    }
    taudem_fast::areadinf_tiled::area_dinf_tiled(
        spec,
        2,
        &[(1.0, 1.0)],
        &store,
        &borders,
        ANGLE_NODATA,
        None,
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

#[test]
fn dinf_cycles_give_the_same_error_in_memory_and_tiled() {
    let mut rng = Rng(9);
    let (mut cyclic, mut clean) = (0, 0);
    for case in 0..80 {
        let width = 1 + rng.below(20) as usize;
        let height = 1 + rng.below(20) as usize;
        let spread = [0.4, 1.0, 1.6, 6.2][case % 4];
        let angles: Vec<f32> = (0..width * height)
            .map(|_| match rng.below(40) {
                0 => ANGLE_NODATA,
                1 => -1.0,
                _ => (rng.below(1000) as f64 * 1e-3 * spread) as f32,
            })
            .collect();
        let grid = Grid::new(width, height).unwrap();
        let spacing = [(1.0, 1.0)];
        let got = try_area_dinf(grid, &angles, ANGLE_NODATA, &spacing, None, false);
        let dual = try_area_dinf_dual(grid, &angles, ANGLE_NODATA, &spacing, None);
        assert_eq!(dual.err(), got.as_ref().err().copied());
        for tile in [1, 3, 8, 30] {
            match (&got, tiled_dinf(width, &angles, tile)) {
                (Err(cycle), Err(message)) => {
                    assert!(message.contains(&cycle.to_string()), "{message} / {cycle}");
                }
                (Ok(_), Ok(())) => {}
                (a, b) => panic!("case {case} tile {tile}: {a:?} {b:?}"),
            }
        }
        match got {
            Ok(area) => {
                clean += 1;
                let missing = |i: &usize| angles[*i] == ANGLE_NODATA;
                let lost = (0..area.len()).filter(|i| !missing(i) && area[*i] == -1.0);
                assert_eq!(lost.count(), 0, "case {case}");
            }
            Err(_) => cyclic += 1,
        }
    }
    assert!(cyclic > 12 && clean > 12, "{cyclic} {clean}");
}

/// Refusing cycles must not refuse our own flow directions: filled terrain
/// made of terraces, pits and nodata, on square and oblong cells.
#[test]
fn flow_kernels_produce_no_cycles() {
    let mut rng = Rng(17);
    for case in 0..240 {
        let width = 5 + rng.below(50) as usize;
        let height = 5 + rng.below(50) as usize;
        let grid = Grid::new(width, height).unwrap();
        let spacing = [[(1.0, 1.0)], [(3.0, 1.0)], [(1.0, 7.0)]][case % 3];
        let levels = 2 + rng.below(6);
        let mut z: Vec<f32> = (0..width * height)
            .map(|i| match rng.below(150) {
                0 if case % 2 == 0 => -9999.0,
                _ => (rng.below(levels) + (i % width) as u64 / 6) as f32,
            })
            .collect();
        pit_remove(grid, &mut z, -9999.0, false, None);
        let p = d8_flow(grid, &z, FEL_NODATA, &spacing, false).direction;
        try_area_d8(grid, &p, false).unwrap_or_else(|e| panic!("case {case}: {e}"));
        let angle = dinf_flow(grid, z, FEL_NODATA, &spacing, false).angle;
        try_area_dinf(grid, &angle, ANGLE_NODATA, &spacing, None, false)
            .unwrap_or_else(|e| panic!("case {case} {spacing:?}: {e}"));
    }
}
