// SPDX-License-Identifier: GPL-3.0-only
//! Cycle detection in the accumulation kernels and in DinfDistDown: exact
//! counts, the same error in memory and tiled, and no false alarm on
//! TauDEM's code-0 rule, on paths that leave the grid or on the directions
//! the flow kernels themselves produce.

use taudem_fast::area_tiled::{AreaOptions, GridDirections, TiledAreaOptions, area_d8_tiled};
use taudem_fast::distdown::{
    DISTANCE_NODATA, DistDownInput, Distance, Statistic, dinf_dist_down, dinf_dist_down_sequential,
    try_dinf_dist_down, try_dinf_dist_down_sequential,
};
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
        let angle = dinf_flow(grid, z.clone(), FEL_NODATA, &spacing, false).angle;
        try_area_dinf(grid, &angle, ANGLE_NODATA, &spacing, None, false)
            .unwrap_or_else(|e| panic!("case {case} {spacing:?}: {e}"));
        let streams: Vec<f32> = (0..width * height)
            .map(|_| f32::from(rng.below(20) == 0))
            .collect();
        for (distance, statistic) in [
            (Distance::Horizontal, Statistic::Average),
            (Distance::Vertical, Statistic::Maximum),
            (Distance::Surface, Statistic::Minimum),
        ] {
            let input = DistDownInput {
                grid,
                angles: &angle,
                angle_nodata: ANGLE_NODATA,
                elevations: Some((&z, FEL_NODATA)),
                streams: &streams,
                weights: None,
                spacing: &spacing,
                distance,
                statistic,
                check_contamination: case % 2 == 0,
            };
            try_dinf_dist_down(&input).unwrap_or_else(|e| panic!("case {case} {spacing:?}: {e}"));
        }
    }
}

/// D-infinity receivers of `i` for the angles [`distdown_angles`] draws on
/// square cells: a multiple of pi/4 drains to one neighbor, an odd multiple
/// of pi/8 to the two around it; anything else (nodata, negative, NaN) to
/// none. Neighbors off the grid or without an angle are not receivers.
fn receivers(width: usize, angles: &[f32], i: usize) -> Vec<usize> {
    let height = angles.len() / width;
    let a = angles[i];
    if !(0.0..7.0).contains(&a) {
        return Vec::new();
    }
    let eighths = (f64::from(a) / std::f64::consts::FRAC_PI_8).round() as usize;
    let directions = if eighths.is_multiple_of(2) {
        vec![eighths / 2 + 1]
    } else {
        vec![eighths / 2 + 1, (eighths / 2 + 1) % 8 + 1]
    };
    directions
        .into_iter()
        .filter_map(|k| {
            let x = (i % width) as isize + DX[k];
            let y = (i / width) as isize + DY[k];
            (x >= 0 && y >= 0 && x < width as isize && y < height as isize)
                .then(|| y as usize * width + x as usize)
        })
        .filter(|&j| angles[j] != ANGLE_NODATA)
        .collect()
}

/// The cells DinfDistDown cannot evaluate, by search: those from which a
/// path of receivers through cells off the stream returns to a cell it
/// passed. A stream cell ends every path.
fn trapped_by_search(width: usize, angles: &[f32], streams: &[f32]) -> Option<FlowCycle> {
    let cells = angles.len();
    let next = |i: usize| -> Vec<usize> {
        if angles[i] == ANGLE_NODATA || streams[i] >= 1.0 {
            Vec::new()
        } else {
            receivers(width, angles, i)
        }
    };
    let reaches = |from: usize| -> Vec<bool> {
        let mut seen = vec![false; cells];
        let mut stack = next(from);
        while let Some(j) = stack.pop() {
            if !seen[j] {
                seen[j] = true;
                stack.extend(next(j));
            }
        }
        seen
    };
    let on_cycle: Vec<bool> = (0..cells).map(|i| reaches(i)[i]).collect();
    let trapped: Vec<usize> = (0..cells)
        .filter(|&i| on_cycle[i] || reaches(i).iter().zip(&on_cycle).any(|(&r, &c)| r && c))
        .collect();
    trapped.first().map(|&first| FlowCycle::DinfDistDown {
        cells: trapped.len() as u64,
        first: (first % width, first / width),
    })
}

fn distdown_angles(rng: &mut Rng, cells: usize, main: u64) -> Vec<f32> {
    (0..cells)
        .map(|_| match rng.below(60) {
            0 => ANGLE_NODATA,
            1 => -1.0,
            2 => f32::NAN,
            3..=40 => (main as f64 * std::f64::consts::FRAC_PI_8) as f32,
            _ => (rng.below(16) as f64 * std::f64::consts::FRAC_PI_8) as f32,
        })
        .collect()
}

fn distdown_input<'a>(
    grid: Grid,
    angles: &'a [f32],
    elevations: &'a [f32],
    streams: &'a [f32],
    method: (Distance, Statistic),
    check_contamination: bool,
) -> DistDownInput<'a> {
    DistDownInput {
        grid,
        angles,
        angle_nodata: ANGLE_NODATA,
        elevations: Some((elevations, -9999.0)),
        streams,
        weights: None,
        spacing: &[(1.0, 1.0)],
        distance: method.0,
        statistic: method.1,
        check_contamination,
    }
}

const METHODS: [(Distance, Statistic); 6] = [
    (Distance::Horizontal, Statistic::Average),
    (Distance::Horizontal, Statistic::Maximum),
    (Distance::Vertical, Statistic::Average),
    (Distance::Vertical, Statistic::Minimum),
    (Distance::Pythagoras, Statistic::Maximum),
    (Distance::Surface, Statistic::Minimum),
];

#[test]
fn distdown_cycles_are_counted_exactly() {
    let mut rng = Rng(23);
    let (mut cyclic, mut clean) = (0, 0);
    for case in 0..160 {
        let width = 1 + rng.below(14) as usize;
        let height = 1 + rng.below(14) as usize;
        let cells = width * height;
        let main = rng.below(16);
        let angles = distdown_angles(&mut rng, cells, main);
        let streams: Vec<f32> = (0..cells)
            .map(|_| match rng.below([4, 12, 1000][case % 3]) {
                0 => 1.0,
                1 => f32::NAN,
                _ => 0.0,
            })
            .collect();
        let z: Vec<f32> = (0..cells).map(|_| rng.below(50) as f32).collect();
        let grid = Grid::new(width, height).unwrap();
        let expected = trapped_by_search(width, &angles, &streams);
        let method = METHODS[case % METHODS.len()];
        for check in [true, false] {
            let input = distdown_input(grid, &angles, &z, &streams, method, check);
            let got = try_dinf_dist_down(&input);
            assert_eq!(got.as_ref().err(), expected.as_ref(), "case {case}");
            assert_eq!(
                try_dinf_dist_down_sequential(&input).err(),
                expected,
                "case {case}"
            );
            let silent = dinf_dist_down(&input);
            assert_eq!(bits(&silent), bits(&dinf_dist_down_sequential(&input)));
            if let Ok(result) = got {
                assert_eq!(bits(&result), bits(&silent), "case {case}");
            }
        }
        match expected {
            Some(_) => cyclic += 1,
            None => clean += 1,
        }
    }
    assert!(cyclic > 40 && clean > 40, "{cyclic} {clean}");
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

fn distdown(width: usize, angles: &[f32], streams: &[f32]) -> Result<Vec<f32>, FlowCycle> {
    let grid = Grid::new(width, angles.len() / width).unwrap();
    let z = vec![0.0; angles.len()];
    let mut result = None;
    for method in METHODS {
        for check in [true, false] {
            let input = distdown_input(grid, angles, &z, streams, method, check);
            let got = try_dinf_dist_down(&input);
            assert_eq!(
                got.as_ref().err(),
                try_dinf_dist_down_sequential(&input).err().as_ref()
            );
            if method == METHODS[0] && check {
                result = Some(got);
            } else {
                assert_eq!(got.err(), result.as_ref().unwrap().as_ref().err().copied());
            }
        }
    }
    result.unwrap()
}

/// Paths that leave the grid, meet nodata or never meet the stream give
/// nodata, as in C++; they are not cycles.
#[test]
fn distdown_edge_exits_are_not_cycles() {
    let east = 0.0f32;
    let west = std::f32::consts::PI;
    let north = std::f32::consts::FRAC_PI_2;
    let nodata = DISTANCE_NODATA;
    // One cell flowing off the grid, with and without a stream.
    assert_eq!(distdown(1, &[east], &[0.0]), Ok(vec![nodata]));
    assert_eq!(distdown(1, &[east], &[1.0]), Ok(vec![0.0]));
    // Nothing but nodata, no flow or NaN.
    assert_eq!(
        distdown(3, &[ANGLE_NODATA; 6], &[1.0; 6]),
        Ok(vec![nodata; 6])
    );
    assert_eq!(
        distdown(2, &[-1.0, f32::NAN], &[0.0; 2]),
        Ok(vec![nodata; 2])
    );
    // A row flowing east off the grid with no stream, and to the stream on
    // the east edge.
    assert_eq!(distdown(4, &[east; 4], &[0.0; 4]), Ok(vec![nodata; 4]));
    assert_eq!(
        distdown(4, &[east; 4], &[0.0, 0.0, 0.0, 1.0]),
        Ok(vec![3.0, 2.0, 1.0, 0.0])
    );
    // Opposed halves: the west half leaves the grid, the east half drains
    // to a stream; between them a cell flows north out of the grid.
    let angles = [west, west, north, east, east];
    let streams = [0.0, 0.0, 0.0, 0.0, 1.0];
    assert_eq!(
        distdown(5, &angles, &streams),
        Ok(vec![nodata, nodata, nodata, 1.0, 0.0])
    );
    // Every cell of a 7 x 5 grid flowing into a nodata hole.
    let mut angles = vec![east; 35];
    angles[3 * 7 + 6] = ANGLE_NODATA;
    let got = distdown(7, &angles, &[0.0; 35]).unwrap();
    assert!(got.iter().all(|&d| d == nodata));
}

/// A stream cell ends the path, so a cycle through it is no cycle; a cell
/// that splits its flow between the stream and a cycle cannot be evaluated.
#[test]
fn a_stream_cell_breaks_a_cycle() {
    let east = 0.0f32;
    let west = std::f32::consts::PI;
    // Cells 1 and 2 drain to each other, but cell 2 is on the stream.
    assert_eq!(
        distdown(4, &[east, east, west, east], &[0.0, 0.0, 1.0, 0.0]),
        Ok(vec![2.0, 1.0, 0.0, DISTANCE_NODATA])
    );
    assert_eq!(
        distdown(4, &[east, west, west, west], &[0.0; 4]),
        Err(FlowCycle::DinfDistDown {
            cells: 4,
            first: (0, 0),
        })
    );
    // The same pair with cell 1 on the stream.
    let got = distdown(4, &[east, west, west, west], &[0.0, 1.0, 0.0, 0.0]).unwrap();
    assert_eq!(&got[..2], &[1.0, 0.0]);
    assert!(got.iter().all(|&d| d != DISTANCE_NODATA), "{got:?}");
    // The cell at (1, 1) drains half east to a stream and half southeast
    // into a pair of cells that drain to each other; the cells west of it
    // and of the pair drain into them.
    let east_southeast = (15.0 * std::f64::consts::FRAC_PI_8) as f32;
    let mut angles = vec![east; 9];
    angles[4] = east_southeast;
    angles[8] = west;
    let mut streams = vec![0.0; 9];
    streams[5] = 1.0;
    let got = distdown(3, &angles, &streams);
    assert_eq!(
        got,
        Err(FlowCycle::DinfDistDown {
            cells: 5,
            first: (0, 1),
        })
    );
    assert!(got.unwrap_err().to_string().contains("contain a cycle"));
}
