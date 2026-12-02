// SPDX-FileCopyrightText: Copyright (c) 2000, Frank Warmerdam <warmerdam@pobox.com>
// SPDX-FileCopyrightText: Copyright (c) 2008-2015, Even Rouault <even dot rouault at spatialys dot com>
// SPDX-FileCopyrightText: Copyright (c) 2026 Qiusheng Wu and Terrio contributors
// SPDX-License-Identifier: GPL-3.0-only AND MIT
//
// The polygon filler and the "all touched" line walker are adapted from
// terrio's `ops/rasterize.rs` (MIT), itself translated from GDAL 3.13.3
// `alg/llrasterize.cpp` and `alg/gdalrasterize.cpp` (MIT).

//! Area-of-interest masks burned as `rasterio.features.geometry_mask(...,
//! all_touched=True)` burns them (GDAL's rasterizer), one band of rows at a
//! time, so that no full-grid mask is held.

/// Polygons in pixel coordinates, ready to burn.
pub struct AoiMask {
    shapes: Vec<Shape>,
    cols: usize,
    rows: usize,
}

struct Shape {
    x: Vec<f64>,
    y: Vec<f64>,
    sizes: Vec<usize>,
    y_range: (f64, f64),
}

/// A polygon in map coordinates: its exterior ring, then its holes.
pub type MapPolygon = Vec<Vec<(f64, f64)>>;

impl AoiMask {
    /// The polygons (each a part of a polygon or multipolygon) on a north-up
    /// grid of `cols` by `rows` cells with geotransform `gt`.
    pub fn new(
        polygons: &[MapPolygon],
        gt: [f64; 6],
        cols: usize,
        rows: usize,
    ) -> Result<Self, String> {
        let [g0, g1, g2, g3, g4, g5] = gt;
        if g2 != 0.0 || g4 != 0.0 || g1 == 0.0 || g5 == 0.0 {
            return Err("area-of-interest masks need a north-up grid".into());
        }
        // GDAL's `GDALInvGeoTransform` for a north-up grid.
        let inv = [-g0 / g1, 1.0 / g1, -g3 / g5, 1.0 / g5];
        let mut shapes = Vec::with_capacity(polygons.len());
        for polygon in polygons {
            let mut shape = Shape {
                x: Vec::new(),
                y: Vec::new(),
                sizes: Vec::new(),
                y_range: (f64::INFINITY, f64::NEG_INFINITY),
            };
            for ring in polygon.iter().filter(|r| !r.is_empty()) {
                // Clockwise and closed, as GDAL collects rings.
                let open = ring.first() != ring.last();
                let mut coords: Vec<(f64, f64)> =
                    ring.iter().copied().chain(open.then(|| ring[0])).collect();
                if !is_clockwise(ring) {
                    coords.reverse();
                }
                for &(x, y) in &coords {
                    shape.x.push(inv[0] + x * inv[1]);
                    shape.y.push(inv[2] + y * inv[3]);
                }
                shape.sizes.push(coords.len());
            }
            if shape.y.is_empty() {
                continue;
            }
            for &y in &shape.y {
                if y.is_nan() {
                    shape.y_range = (f64::NAN, f64::NAN);
                    break;
                }
                shape.y_range = (shape.y_range.0.min(y), shape.y_range.1.max(y));
            }
            shapes.push(shape);
        }
        Ok(Self { shapes, cols, rows })
    }

    /// Burns rows `row0..row0 + rows` of the mask (`rows * cols` cells, set to
    /// `true` where a polygon touches the cell).
    pub fn burn(&self, row0: usize, rows: usize, mask: &mut [bool]) {
        let mut b = Burner {
            mask,
            row0,
            rows,
            cols: self.cols,
        };
        let (nx, ny) = (self.cols as i32, self.rows as i32);
        for shape in &self.shapes {
            let (y0, y1) = shape.y_range;
            let touches = !y0.is_finite()
                || !y1.is_finite()
                || (y1.floor() + 2.0 >= row0 as f64 && y0.floor() - 2.0 < (row0 + rows) as f64);
            if touches {
                line_all_touched(&mut b, nx, ny, shape);
                filled_polygon(&mut b, nx, ny, shape);
            }
        }
    }
}

fn is_clockwise(r: &[(f64, f64)]) -> bool {
    let n = r.len();
    if n < 3 {
        return false;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (a, b) = (r[i], r[(i + 1) % n]);
        sum += (b.0 - a.0) * (b.1 + a.1);
    }
    sum > 0.0
}

struct Burner<'a> {
    mask: &'a mut [bool],
    row0: usize,
    rows: usize,
    cols: usize,
}

impl Burner<'_> {
    fn point(&mut self, y: i32, x: i32) {
        if let Some(row) = (y as usize)
            .checked_sub(self.row0)
            .filter(|r| *r < self.rows)
        {
            self.mask[row * self.cols + x as usize] = true;
        }
    }

    fn scanline(&mut self, y: i32, x_start: i32, x_end: i32) {
        let x_start = x_start.max(0);
        let x_end = x_end.min(self.cols as i32 - 1);
        if x_start > x_end {
            return;
        }
        if let Some(row) = (y as usize)
            .checked_sub(self.row0)
            .filter(|r| *r < self.rows)
        {
            let row = row * self.cols;
            self.mask[row + x_start as usize..=row + x_end as usize].fill(true);
        }
    }
}

fn off_target(x: f64, y: f64, x_end: f64, y_end: f64, nx: i32, ny: i32) -> bool {
    (y < 0.0 && y_end < 0.0)
        || (y > ny as f64 && y_end > ny as f64)
        || (x < 0.0 && x_end < 0.0)
        || (x > nx as f64 && x_end > nx as f64)
}

fn in_int_range(v: f64) -> bool {
    v >= i32::MIN as f64 && v <= i32::MAX as f64
}

/// GDAL's `GDALdllImageLineAllTouched` for polygon rings (`bIntersectOnly`).
fn line_all_touched(b: &mut Burner<'_>, nx: i32, ny: i32, p: &Shape) {
    const EPSILON_INTERSECT_ONLY: f64 = 1e-4;
    let (nxf, nyf) = (nx as f64, ny as f64);
    let mut n = 0;
    for &size in &p.sizes {
        for j in 1..size {
            let (mut x, mut y, mut x_end, mut y_end) =
                (p.x[n + j - 1], p.y[n + j - 1], p.x[n + j], p.y[n + j]);
            if off_target(x, y, x_end, y_end, nx, ny)
                || ![x, y, x_end, y_end].into_iter().all(in_int_range)
            {
                continue;
            }
            if x > x_end {
                std::mem::swap(&mut x, &mut x_end);
                std::mem::swap(&mut y, &mut y_end);
            }
            // Vertical lines.
            if (x - x_end).abs() < 0.01 {
                if (x - x.round()).abs() < EPSILON_INTERSECT_ONLY
                    && (x_end - x_end.round()).abs() < EPSILON_INTERSECT_ONLY
                {
                    continue;
                }
                if y_end < y {
                    std::mem::swap(&mut y, &mut y_end);
                }
                let ix = x_end.floor() as i32;
                let mut iy = y.floor() as i32;
                let mut iy_end = (y_end - EPSILON_INTERSECT_ONLY).floor() as i32;
                if ix < 0 || ix >= nx {
                    continue;
                }
                iy = iy.max(0);
                if iy_end >= ny {
                    iy_end = ny - 1;
                }
                while iy <= iy_end {
                    b.point(iy, ix);
                    iy += 1;
                }
                continue;
            }
            // Horizontal lines.
            if (y - y_end).abs() < 0.01 {
                if (y - y.round()).abs() < EPSILON_INTERSECT_ONLY
                    && (y_end - y_end.round()).abs() < EPSILON_INTERSECT_ONLY
                {
                    continue;
                }
                if x_end < x {
                    std::mem::swap(&mut x, &mut x_end);
                }
                let mut ix = x.floor() as i32;
                let iy = y.floor() as i32;
                let mut ix_end = (x_end - EPSILON_INTERSECT_ONLY).floor() as i32;
                if iy < 0 || iy >= ny {
                    continue;
                }
                ix = ix.max(0);
                if ix_end >= nx {
                    ix_end = nx - 1;
                }
                while ix <= ix_end {
                    b.point(iy, ix);
                    ix += 1;
                }
                continue;
            }
            // General case: left to right, sloped.
            let slope = (y_end - y) / (x_end - x);
            if x_end > nxf {
                y_end -= (x_end - nxf) * slope;
                x_end = nxf;
            }
            if x < 0.0 {
                y += (0.0 - x) * slope;
                x = 0.0;
            }
            if y_end > y {
                if y < 0.0 {
                    x += (0.0 - y) / slope;
                    y = 0.0;
                }
                if y_end >= nyf {
                    x_end += (y_end - nyf) / slope;
                    if x_end > nxf {
                        x_end = nxf;
                    }
                }
            } else {
                if y >= nyf {
                    x += (nyf - y) / slope;
                    y = nyf;
                }
                if y_end < 0.0 {
                    x_end -= (y_end - 0.0) / slope;
                }
            }
            while x >= 0.0 && x < x_end {
                let ix = x.floor() as i32;
                let iy = y.floor() as i32;
                if iy >= 0 && iy < ny {
                    b.point(iy, ix);
                }
                let mut step_x = (x + 1.0).floor() - x;
                let mut step_y = step_x * slope;
                if (y + step_y).floor() as i32 == iy {
                    x += step_x;
                    y += step_y;
                } else if slope < 0.0 {
                    step_y = iy as f64 - y;
                    if step_y > -0.000000001 {
                        step_y = -0.000000001;
                    }
                    step_x = step_y / slope;
                    x += step_x;
                    y += step_y;
                } else {
                    step_y = (iy + 1) as f64 - y;
                    if step_y < 0.000000001 {
                        step_y = 0.000000001;
                    }
                    step_x = step_y / slope;
                    x += step_x;
                    y += step_y;
                }
            }
        }
        n += size;
    }
}

/// GDAL's `GDALdllImageFilledPolygon`: even-odd scanline filling, pixel centres inside.
fn filled_polygon(b: &mut Burner<'_>, nx: i32, ny: i32, p: &Shape) {
    let n = p.x.len();
    if n == 0 {
        return;
    }
    let (mut dminy, mut dmaxy) = (p.y[0], p.y[0]);
    for &y in &p.y[1..] {
        if y < dminy {
            dminy = y;
        } else if y > dmaxy {
            dmaxy = y;
        }
    }
    let miny = dminy.max(0.0) as i32;
    let maxy = dmaxy.min((ny - 1) as f64) as i32;
    let (miny, maxy) = (
        miny.max(b.row0 as i32),
        maxy.min((b.row0 + b.rows) as i32 - 1),
    );
    let (minx, maxx) = (0, nx - 1);
    let mut ints: Vec<i32> = Vec::with_capacity(n);
    for y in miny..=maxy {
        ints.clear();
        let dy = y as f64 + 0.5;
        let (mut part, mut part_offset) = (0, 0);
        for i in 0..n {
            if i == part_offset + p.sizes[part] {
                part_offset += p.sizes[part];
                part += 1;
            }
            let (ind1, ind2) = if i == part_offset {
                (part_offset + p.sizes[part] - 1, part_offset)
            } else {
                (i - 1, i)
            };
            let (mut dy1, mut dy2) = (p.y[ind1], p.y[ind2]);
            if (dy1 < dy && dy2 < dy) || (dy1 > dy && dy2 > dy) {
                continue;
            }
            let (dx1, dx2);
            if dy1 < dy2 {
                dx1 = p.x[ind1];
                dx2 = p.x[ind2];
            } else if dy1 > dy2 {
                std::mem::swap(&mut dy1, &mut dy2);
                dx2 = p.x[ind1];
                dx1 = p.x[ind2];
            } else {
                // Horizontal segments at the bottom of the polygon are filled on their own.
                if p.x[ind1] > p.x[ind2] {
                    let h1 = (p.x[ind2] + 0.5).floor();
                    let h2 = (p.x[ind1] + 0.5).floor();
                    if h1 > maxx as f64 || h2 <= 0.0 {
                        continue;
                    }
                    let h1 = h1.max(0.0) as i32;
                    let h2 = h2.min(nx as f64) as i32;
                    b.scanline(y, h1, h2 - 1);
                }
                continue;
            }
            if dy < dy2 && dy >= dy1 {
                let intersect = ((dy - dy1) * (dx2 - dx1) / (dy2 - dy1) + dx1)
                    .clamp(i32::MIN as f64, i32::MAX as f64);
                ints.push((intersect + 0.5).floor() as i32);
            }
        }
        ints.sort_unstable();
        for pair in ints.as_chunks::<2>().0 {
            if pair[0] <= maxx && pair[1] > minx {
                b.scanline(y, pair[0], pair[1] - 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_touched_square_by_bands() {
        // A square from (1.5, 1.5) to (3.5, 3.5) cells touches cells 1..=3.
        let gt = [0.0, 1.0, 0.0, 6.0, 0.0, -1.0];
        let square = vec![vec![
            (1.5, 4.5),
            (3.5, 4.5),
            (3.5, 2.5),
            (1.5, 2.5),
            (1.5, 4.5),
        ]];
        let mask = AoiMask::new(&[square], gt, 6, 6).unwrap();
        let mut whole = vec![false; 36];
        mask.burn(0, 6, &mut whole);
        let mut banded = vec![false; 36];
        for r in 0..6 {
            mask.burn(r, 1, &mut banded[r * 6..(r + 1) * 6]);
        }
        assert_eq!(whole, banded);
        let count = whole.iter().filter(|&&v| v).count();
        assert_eq!(count, 9);
    }
}
