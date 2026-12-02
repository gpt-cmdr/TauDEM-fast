// SPDX-License-Identifier: GPL-3.0-only
//! Out-of-core D8 watershed labels, seeded by the sparse StreamNet solve.
//!
//! First trace only the paths from tile perimeters to local seeds or exits.
//! Resolve the resulting functional graph (one successor per perimeter cell).
//! A second tile-local walk then uses the final labels at boundary crossings.

use crate::streamnet::{StreamSeed, WATERSHED_NODATA};
use crate::tiling::{Rect, Result, TileId, TileSpec, TileStore, workers};
use crate::{DX, DY};

const UNSET: i64 = i64::MIN;
const VISITING: i64 = i64::MIN + 1;
const NODATA: i64 = WATERSHED_NODATA as i64;
const EXIT_BASE: i64 = -(1 << 32);

pub struct Watersheds {
    spec: TileSpec,
    offsets: Vec<usize>,
    boundary: Vec<i64>,
    seeds: Vec<Vec<(u32, i32, i16)>>,
}

impl Watersheds {
    pub fn solve(
        spec: TileSpec,
        directions: &TileStore<u8>,
        seeds: Vec<StreamSeed>,
        threads: usize,
    ) -> Result<Self> {
        let mut tiles = Self {
            spec,
            offsets: Vec::with_capacity(spec.tile_count() + 1),
            boundary: Vec::new(),
            seeds: vec![Vec::new(); spec.tile_count()],
        };
        let width = spec.raster_width();
        for seed in seeds {
            let (id, cell) = spec.locate(seed.cell % width, seed.cell / width);
            tiles.seeds[spec.index(id)].push((cell, seed.label, seed.order));
        }
        let mut total = 0;
        for id in spec.row_major() {
            tiles.offsets.push(total);
            total += perimeter(spec.rect(id)).count();
        }
        tiles.offsets.push(total);

        let parts = workers::map(threads, spec.tile_count(), |index| {
            let id = spec.id_at(index);
            let rect = spec.rect(id);
            let codes = directions.get(id)?.ok_or_else(|| {
                crate::tiling::Error::Invalid(format!("missing directions for {id:?}"))
            })?;
            let mut state = vec![UNSET; rect.cells()];
            tiles.seed(index, &mut state, None);
            Ok(perimeter(rect)
                .map(|cell| tiles.trace(rect, &codes, &mut state, cell, |i| EXIT_BASE - i as i64))
                .collect::<Vec<_>>())
        })?;
        tiles.boundary = Vec::with_capacity(total);
        for part in parts {
            tiles.boundary.extend(part);
        }
        resolve(&mut tiles.boundary);
        Ok(tiles)
    }

    pub fn emit(
        &self,
        id: TileId,
        codes: &[u8],
        scratch: &mut Vec<i64>,
        labels: &mut Vec<i32>,
        mut order: Option<&mut Vec<i16>>,
    ) {
        let rect = self.spec.rect(id);
        let index = self.spec.index(id);
        let boundary = &self.boundary[self.offsets[index]..self.offsets[index + 1]];
        if let Some(order) = &mut order {
            order.clear();
            order.resize(rect.cells(), 0);
        }
        if self.seeds[index].is_empty() && boundary.iter().all(|&label| label == NODATA) {
            labels.clear();
            labels.resize(rect.cells(), WATERSHED_NODATA);
            return;
        }
        scratch.clear();
        scratch.resize(rect.cells(), UNSET);
        self.seed(
            index,
            scratch,
            order.as_mut().map(|order| order.as_mut_slice()),
        );
        // Seed the resolved perimeter up front. The immediate neighbors
        // outside this tile are only needed while constructing the graph.
        for (cell, &label) in perimeter(rect).zip(boundary) {
            scratch[cell] = label;
        }
        labels.clear();
        labels.extend(
            (0..rect.cells())
                .map(|cell| self.trace(rect, codes, scratch, cell, |i| self.boundary[i]) as i32),
        );
    }

    fn seed(&self, index: usize, state: &mut [i64], mut order: Option<&mut [i16]>) {
        for &(cell, label, strahler) in &self.seeds[index] {
            state[cell as usize] = i64::from(label);
            if let Some(order) = &mut order {
                order[cell as usize] = strahler;
            }
        }
    }

    fn trace(
        &self,
        rect: Rect,
        codes: &[u8],
        state: &mut [i64],
        start: usize,
        outside: impl Fn(usize) -> i64,
    ) -> i64 {
        let mut cell = start;
        let label = loop {
            match state[cell] {
                UNSET => state[cell] = VISITING,
                VISITING => break NODATA,
                label => break label,
            }
            match step(rect, cell, codes[cell]) {
                Step::Local(next) => cell = next,
                Step::Outside(x, y) => break self.entry(x, y).map_or(NODATA, &outside),
                Step::End => break NODATA,
            }
        };
        cell = start;
        while state[cell] == VISITING {
            state[cell] = label;
            let Step::Local(next) = step(rect, cell, codes[cell]) else {
                break;
            };
            cell = next;
        }
        label
    }

    fn entry(&self, x: usize, y: usize) -> Option<usize> {
        if x >= self.spec.raster_width() || y >= self.spec.raster_height() {
            return None;
        }
        let id = self.spec.tile_of(x, y);
        let rect = self.spec.rect(id);
        let (x, y) = (x - rect.x, y - rect.y);
        let index = if y == 0 {
            x
        } else if y + 1 == rect.height {
            rect.width + x
        } else {
            debug_assert!(x == 0 || x + 1 == rect.width);
            2 * rect.width + (y - 1) * rect.width.min(2) + usize::from(x != 0)
        };
        Some(self.offsets[self.spec.index(id)] + index)
    }
}

/// Top and bottom rows followed by the sides, with no duplicate corners.
fn perimeter(rect: Rect) -> impl Iterator<Item = usize> {
    let bottom = usize::from(rect.height > 1) * rect.width;
    let last = (rect.height - 1) * rect.width;
    (0..rect.width)
        .chain(last..last + bottom)
        .chain((1..rect.height - 1).flat_map(move |y| {
            let left = y * rect.width;
            [left, left + rect.width - 1]
                .into_iter()
                .take(rect.width.min(2))
        }))
}

enum Step {
    Local(usize),
    Outside(usize, usize),
    End,
}

#[inline]
fn step(rect: Rect, cell: usize, code: u8) -> Step {
    if !(1..=8).contains(&code) {
        return Step::End;
    }
    let k = usize::from(code);
    let x = (cell % rect.width).wrapping_add_signed(DX[k]);
    let y = (cell / rect.width).wrapping_add_signed(DY[k]);
    if x < rect.width && y < rect.height {
        Step::Local(y * rect.width + x)
    } else {
        Step::Outside(rect.x.wrapping_add(x), rect.y.wrapping_add(y))
    }
}

fn resolve(boundary: &mut [i64]) {
    for start in 0..boundary.len() {
        let mut cell = start;
        let label = loop {
            let value = boundary[cell];
            if value > i64::from(i32::MAX) {
                break NODATA;
            }
            if value > EXIT_BASE {
                break value;
            }
            boundary[cell] = value ^ i64::MIN;
            cell = (EXIT_BASE - value) as usize;
        };
        cell = start;
        while boundary[cell] > i64::from(i32::MAX) {
            let exit = boundary[cell] ^ i64::MIN;
            boundary[cell] = label;
            cell = (EXIT_BASE - exit) as usize;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streamnet::{
        SparseSample, StreamGeometry, StreamOptions, StreamSample, sparse_streamnet, streamnet,
    };
    use crate::tiling::{CacheConfig, StoreOptions};
    use crate::{DIRECTION_NODATA, Grid};

    fn options() -> StreamOptions<'static> {
        StreamOptions {
            ranks: 3,
            single_watershed: false,
            geometry: StreamGeometry {
                transform: [0.0, 1.0, 0.0, 0.0, 0.0, -1.0],
                geographic: false,
            },
            spacing: &[(1.0, 1.0)],
            cell_area: 1.0,
        }
    }

    #[test]
    fn tile_perimeters_match_dense_watersheds() {
        let width = 11;
        let height = 7;
        let grid = Grid::new(width, height).unwrap();
        let mut direction = vec![DIRECTION_NODATA; width * height];
        // A long diagonal to a stream, a route through several tiles back
        // to its own tile, and a cycle straddling a tile corner.
        for (x, y, code) in [
            (0, 0, 8),
            (1, 1, 8),
            (2, 2, 8),
            (3, 3, 8),
            (4, 4, 1),
            (5, 4, 1),
            (6, 4, 1),
            (7, 4, 3),
            (7, 3, 3),
            (7, 2, 3),
            (7, 1, 5),
            (6, 1, 5),
            (5, 1, 1),
            (8, 2, 8),
            (9, 3, 4),
        ] {
            direction[y * width + x] = code;
        }
        let hits = [width + 5, 4 * width + 4, 4 * width + 6, 4 * width + 8];
        let mut source = vec![0; grid.cells()];
        let sparse: Vec<_> = hits
            .into_iter()
            .map(|cell| {
                source[cell] = 1;
                SparseSample {
                    cell,
                    elevation: 10.0,
                    area: 1.0,
                    direction: direction[cell],
                    outlet_id: None,
                }
            })
            .collect();
        let samples: Vec<_> = sparse
            .iter()
            .filter(|s| (1..=8).contains(&s.direction))
            .map(|s| StreamSample {
                cell: s.cell as u32,
                elevation: s.elevation,
                area: s.area,
                outlet_id: s.outlet_id,
            })
            .collect();
        let expected = streamnet(grid, &direction, &source, &samples, options()).unwrap();
        let (links, seeds) = sparse_streamnet(width, height, &sparse, options()).unwrap();
        let mut trees = (Vec::new(), Vec::new());
        let mut reference = (Vec::new(), Vec::new());
        crate::streamnet::write_tree_and_coords(&mut trees.0, &mut trees.1, &links).unwrap();
        crate::streamnet::write_tree_and_coords(
            &mut reference.0,
            &mut reference.1,
            &expected.links,
        )
        .unwrap();
        assert_eq!(trees, reference);
        for (cols, rows) in [(1, 3), (3, 1), (3, 3), (5, 4), (width, height)] {
            let spec = TileSpec::new(width, height, cols, rows).unwrap();
            let store = TileStore::new(CacheConfig::new(1 << 20, None), StoreOptions::default());
            for id in spec.row_major() {
                let rect = spec.rect(id);
                let tile: Vec<_> = (rect.y..rect.bottom())
                    .flat_map(|y| {
                        direction[y * width + rect.x..y * width + rect.right()]
                            .iter()
                            .copied()
                    })
                    .collect();
                store.put_owned(id, tile).unwrap();
            }
            let watersheds = Watersheds::solve(spec, &store, seeds.clone(), 2).unwrap();
            let (mut scratch, mut labels, mut order) = (Vec::new(), Vec::new(), Vec::new());
            for id in spec.row_major() {
                let codes = store.get(id).unwrap().unwrap();
                watersheds.emit(id, &codes, &mut scratch, &mut labels, Some(&mut order));
                for (local, (&label, &order)) in labels.iter().zip(&order).enumerate() {
                    let (x, y) = spec.global_coords(id, local as u32);
                    assert_eq!(
                        (label, order),
                        (
                            expected.labels[y * width + x],
                            expected.order[y * width + x]
                        )
                    );
                }
            }
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn sparse_coordinates_extend_past_u32_raster_indices() {
        let side = 70_000;
        let cell = side * (side - 1) + 30_000;
        assert!(cell > u32::MAX as usize);
        let samples = [SparseSample {
            cell,
            elevation: 10.0,
            area: 1.0,
            direction: 7,
            outlet_id: None,
        }];
        let (links, seeds) = sparse_streamnet(side, side, &samples, options()).unwrap();
        assert_eq!((links.len(), seeds[0].cell, seeds[0].order), (1, cell, 1));
        assert_eq!(links[0].coords[0].x, 30_000.5);
    }
}
