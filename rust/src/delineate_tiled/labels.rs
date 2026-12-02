// SPDX-License-Identifier: GPL-3.0-only
//! Tile-backed input and bounded row bands for the catchment polygonizer.

use taudem_fast::polygonize::{BACKGROUND, LabelRows};
use taudem_fast::tiling::{self, StoreOptions, Tier, TileCache, TileId, TileSpec, TileStore};

use super::{EDGE, VALID};
use crate::polygonize_cmd::Qa;

/// Split each label tile into short, losslessly compressed stripes. The
/// polygonizer reads each full-width band and its one-row north halo without
/// decoding a whole tile row per band. These share the bounded spill cache
/// with the direction/coverage tiles, which are removed as labels are made.
pub(super) struct LabelTiles {
    spec: TileSpec,
    pub(super) rows_per_band: usize,
    bands_per_tile: usize,
    /// Includes the vertex-only bottom row.
    pub(super) count: usize,
    labels: TileStore<i32>,
    coverage: TileStore<u8>,
}

impl LabelTiles {
    pub(super) fn new(spec: TileSpec, cache: &TileCache) -> Self {
        let (_, th) = spec.tile_size();
        // Label, edge, validity and AOI masks: at most about 16 MiB
        // per band (22 rows plus the halo at 93k columns).
        let rows_per_band = ((16 << 20) / (8 * spec.raster_width()))
            .saturating_sub(1)
            .clamp(1, th.min(64));
        let bands_per_tile = th.div_ceil(rows_per_band);
        let last = spec.rect(TileId::new(0, spec.tiles_y() - 1)).height;
        let count =
            (spec.tiles_y() as usize - 1) * bands_per_tile + last.div_ceil(rows_per_band) + 1;
        let compressed = StoreOptions {
            initial: Tier::Compressed,
            ..StoreOptions::default()
        };
        Self {
            spec,
            rows_per_band,
            bands_per_tile,
            count,
            labels: cache.store("delineate.labels", compressed),
            coverage: cache.store("delineate.label_coverage", compressed),
        }
    }

    pub(super) fn rows(&self, band: usize) -> std::ops::Range<usize> {
        let height = self.spec.raster_height();
        if band + 1 == self.count {
            return height..height + 1;
        }
        let th = self.spec.tile_size().1;
        let tile_y = band / self.bands_per_tile;
        let start = tile_y * th + (band % self.bands_per_tile) * self.rows_per_band;
        start
            ..(start + self.rows_per_band)
                .min((tile_y + 1) * th)
                .min(height)
    }

    fn band_of(&self, row: usize) -> usize {
        let th = self.spec.tile_size().1;
        row / th * self.bands_per_tile + row % th / self.rows_per_band
    }

    pub(super) fn store(&self, id: TileId, labels: &[i32], coverage: &[u8]) -> tiling::Result<()> {
        let rect = self.spec.rect(id);
        let first = self.band_of(rect.y);
        for (i, (l, c)) in labels
            .chunks(rect.width * self.rows_per_band)
            .zip(coverage.chunks(rect.width * self.rows_per_band))
            .enumerate()
        {
            let stripe = TileId::new(id.tx, (first + i) as u32);
            self.labels.put(stripe, l)?;
            self.coverage.put(stripe, c)?;
        }
        Ok(())
    }

    fn read(
        &self,
        row: usize,
        rows: usize,
        labels: &mut [i32],
        coverage: &mut [u8],
    ) -> tiling::Result<()> {
        let w = self.spec.raster_width();
        let mut z = Vec::new();
        let mut mask = Vec::new();
        let mut y = row;
        while y < row + rows {
            let band = self.band_of(y);
            let range = self.rows(band);
            let end = range.end.min(row + rows);
            for tx in 0..self.spec.tiles_x() {
                let id = TileId::new(tx, band as u32);
                let rect = self
                    .spec
                    .rect(self.spec.tile_of(tx as usize * self.spec.tile_size().0, y));
                self.labels.get_into(id, &mut z)?;
                self.coverage.get_into(id, &mut mask)?;
                for r in y..end {
                    let si = (r - range.start) * rect.width;
                    let di = (r - row) * w + rect.x;
                    coverage[di..di + rect.width].copy_from_slice(&mask[si..si + rect.width]);
                    for j in 0..rect.width {
                        let l = z[si + j];
                        labels[di + j] = if l >= 0 && mask[si + j] & VALID != 0 {
                            l
                        } else {
                            BACKGROUND
                        };
                    }
                }
            }
            y = end;
        }
        Ok(())
    }
}

pub(super) struct LabelSource<'a> {
    pub(super) tiles: &'a LabelTiles,
    pub(super) qa: &'a Qa,
}

impl LabelRows for LabelSource<'_> {
    fn read(
        &self,
        row: usize,
        rows: usize,
        halo_rows: usize,
        labels: &mut [i32],
        edge: &mut [bool],
    ) -> std::result::Result<(), String> {
        let width = self.tiles.spec.raster_width();
        let mut coverage = vec![0; rows * width];
        self.tiles
            .read(row, rows, labels, &mut coverage)
            .map_err(|e| e.to_string())?;
        for (dst, &c) in edge.iter_mut().zip(&coverage) {
            *dst = c & EDGE != 0;
        }
        let own = halo_rows * width;
        let valid: Vec<_> = coverage[own..].iter().map(|&c| c & VALID != 0).collect();
        self.qa.add(width, row + halo_rows, &valid, &edge[own..]);
        Ok(())
    }
}
