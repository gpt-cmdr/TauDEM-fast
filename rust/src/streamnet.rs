// SPDX-License-Identifier: GPL-3.0-only
//! TauDEM StreamNet on a sparse D8 graph, with virtual MPI row strips.

mod msvcr120;
mod ranks;
mod writers;

pub use writers::{
    DecimalTies, write_shapefile, write_shapefile_with_ties, write_tree_and_coords,
    write_tree_and_coords_with_ties,
};

use crate::Grid;
use std::collections::HashMap;

pub const WATERSHED_NODATA: i32 = -2_147_483_647;
const NONE: u32 = u32::MAX;

/// Raster metadata used by StreamNet. As in TauDEM, coordinates use the
/// filled DEM's origin and absolute cell sizes, and ignore affine rotation.
#[derive(Clone, Copy, Debug)]
pub struct StreamGeometry {
    pub transform: [f64; 6],
    pub geographic: bool,
}

impl StreamGeometry {
    fn center(self, grid: Grid, cell: usize) -> (f64, f64) {
        let [left, dx, _, top, _, dy] = self.transform;
        let (dx, dy) = (dx.abs(), dy.abs());
        (
            (left + dx / 2.0) + (cell % grid.width()) as f64 * dx,
            (top - dy / 2.0) - (cell / grid.width()) as f64 * dy,
        )
    }

    fn distance(self, from: StreamCoord, to: StreamCoord) -> f64 {
        let (mut dx, mut dy) = (to.x - from.x, to.y - from.y);
        if self.geographic {
            (dx, dy) = geographic_length(dx, dy, to.y);
        }
        (dx * dx + dy * dy).sqrt()
    }
}

/// The same ellipsoid and arithmetic order as tiffIO::geotoLength.
pub(crate) fn geographic_length(dx: f64, dy: f64, latitude: f64) -> (f64, f64) {
    const A: f64 = 6_378_137.0;
    const B: f64 = 6_356_752.314;
    #[allow(clippy::approx_constant)]
    const PI: f64 = 3.14159265359;
    let dx = dx * PI / 180.0;
    let dy = dy * PI / 180.0;
    let lat = latitude * PI / 180.0;
    let beta = (B / A * lat.tan()).atan();
    let cos = beta.cos();
    let ratio = cos / lat.cos();
    let dbeta = dy * (B / A) * ratio * ratio;
    let dy = (((A * beta.sin()).powi(2) + (B * cos).powi(2)) * dbeta.powi(2)).sqrt();
    (A * cos * dx.abs(), dy)
}

/// Raster samples needed only for stream cells. The cell is a row-major index.
#[derive(Clone, Copy, Debug)]
pub struct StreamSample {
    pub cell: u32,
    pub elevation: f32,
    pub area: f32,
    pub outlet_id: Option<i32>,
}

/// A threshold hit in a tiled raster. Its full raster coordinate can
/// exceed 32 bits even when the stream graph's own indices fit in u32.
#[derive(Clone, Copy, Debug)]
pub struct SparseSample {
    pub cell: usize,
    pub elevation: f32,
    pub area: f32,
    pub direction: u8,
    pub outlet_id: Option<i32>,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamOptions<'a> {
    pub ranks: u32,
    pub single_watershed: bool,
    pub geometry: StreamGeometry,
    /// TauDEM cell width and height from the direction raster, either one
    /// projected pair or one pair per raster row.
    pub spacing: &'a [(f64, f64)],
    /// Product of the source raster's mid-row cell width and height.
    pub cell_area: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamCoord {
    pub x: f64,
    pub y: f64,
    pub distance_to_outlet: f32,
    pub elevation: f32,
    pub contributing_area: f32,
}

#[derive(Clone, Debug)]
pub struct StreamLink {
    pub id: i32,
    pub downstream: i32,
    pub upstream: [i32; 2],
    pub order: i16,
    pub magnitude: u32,
    pub outlet_id: i32,
    /// Upstream to downstream, as written to coord.dat.
    pub coords: Vec<StreamCoord>,
    pub metrics: LinkMetrics,
}

impl StreamLink {
    /// Downstream to upstream, as written to streams.shp. A singleton is
    /// repeated to form a valid PolyLine.
    pub fn polyline(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        let singleton = self.coords.first().filter(|_| self.coords.len() == 1);
        self.coords
            .iter()
            .rev()
            .chain(singleton)
            .map(|p| (p.x, p.y))
    }
}

/// Unrounded values of the real fields in TauDEM's stream shapefile.
#[derive(Clone, Copy, Debug, Default)]
pub struct LinkMetrics {
    pub length: f64,
    pub straight_length: f64,
    pub drop: f32,
    pub slope: f64,
    pub upstream_area: f32,
    pub downstream_area: f32,
    pub upstream_distance: f32,
    pub downstream_distance: f32,
    pub middle_distance: f32,
}

impl LinkMetrics {
    fn from_coords(coords: &[StreamCoord], geometry: StreamGeometry) -> Self {
        let first = coords[0];
        let last = coords[coords.len() - 1];
        let mut length = 0.0;
        let mut downstream_area = first.contributing_area;
        let mut previous = first;
        for &point in &coords[1..] {
            let step = geometry.distance(previous, point);
            if step > 0.0 {
                length += step;
                // Area immediately upstream of the downstream junction.
                downstream_area = previous.contributing_area;
                previous = point;
            }
        }
        let drop = first.elevation - last.elevation;
        Self {
            length,
            straight_length: geometry.distance(first, last),
            drop,
            slope: if length > 0.0 {
                f64::from(drop) / length
            } else {
                0.0
            },
            upstream_area: first.contributing_area,
            downstream_area,
            upstream_distance: first.distance_to_outlet,
            downstream_distance: last.distance_to_outlet,
            middle_distance: (first.distance_to_outlet + last.distance_to_outlet) * 0.5,
        }
    }
}

#[derive(Debug)]
pub struct StreamNetwork {
    /// In TauDEM tree and shapefile record order.
    pub links: Vec<StreamLink>,
    pub labels: Vec<i32>,
    pub order: Vec<i16>,
}

struct Node {
    cell: usize,
    direction: u8,
    terminal: bool,
    downstream: u32,
    first_inflow: u32,
    next_inflow: u32,
    pending: i16,
    link: u32,
    border_link: u32,
    outlet_id: Option<i32>,
    point: StreamCoord,
}

/// Row-major indices requiring elevation and area samples. The source mask
/// uses 0 for background or nodata, 1 for standard stream cells, and values
/// greater than 1 for positive non-binary source cells.
pub fn stream_cells<'a>(direction: &'a [u8], source: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    direction
        .iter()
        .zip(source)
        .enumerate()
        .filter_map(|(i, (&p, &src))| (src > 0 && (1..=8).contains(&p)).then_some(i))
}

/// Delineates links and catchments without file I/O. Supply one sample per
/// cell returned by [stream_cells], in that order. Grids are row-major, with
/// directions encoded as 1â€“8 and other codes treated as unrouteable.
pub fn streamnet(
    grid: Grid,
    direction: &[u8],
    source: &[u8],
    samples: &[StreamSample],
    options: StreamOptions<'_>,
) -> Result<StreamNetwork, String> {
    if direction.len() != grid.cells() || source.len() != grid.cells() {
        return Err("StreamNet inputs must match the grid dimensions".into());
    }
    let mut indices = stream_cells(direction, source);
    if !samples
        .iter()
        .all(|sample| indices.next() == Some(sample.cell as usize))
        || indices.next().is_some()
    {
        return Err(
            "StreamNet samples must match the active stream cells in row-major order".into(),
        );
    }
    let mut order = vec![0; grid.cells()];
    let mut labels = vec![UNSET; grid.cells()];
    let links = solve_links(
        grid,
        samples.iter().map(|s| SparseSample {
            cell: s.cell as usize,
            elevation: s.elevation,
            area: s.area,
            outlet_id: s.outlet_id,
            direction: direction[s.cell as usize],
        }),
        |cell, _| source[cell] != 1,
        options,
        |_, cell, seed, strahler| {
            labels[cell] = seed;
            order[cell] = strahler;
        },
    )?;
    label_watersheds(
        grid,
        direction,
        source,
        options.single_watershed,
        &mut labels,
    );
    Ok(StreamNetwork {
        links,
        labels,
        order,
    })
}

/// Seed of the receiving link and order for one routable stream pixel.
#[derive(Clone, Copy, Debug)]
pub struct StreamSeed {
    pub cell: usize,
    pub label: i32,
    pub order: i16,
}

/// Solves the same network as [streamnet] from row-major Threshold hits.
/// Unrouteable hits are retained for terminal detection but emit no seed.
pub fn sparse_streamnet(
    width: usize,
    height: usize,
    samples: &[SparseSample],
    options: StreamOptions<'_>,
) -> Result<(Vec<StreamLink>, Vec<StreamSeed>), String> {
    let grid = Grid::new_wide(width, height).ok_or("invalid StreamNet dimensions")?;
    if samples.windows(2).any(|pair| pair[0].cell >= pair[1].cell)
        || samples.last().is_some_and(|s| s.cell >= grid.cells())
    {
        return Err("StreamNet samples must be in-bounds and strictly row-major".into());
    }
    let routed = || {
        samples
            .iter()
            .copied()
            .filter(|s| (1..=8).contains(&s.direction))
    };
    let mut seeds: Vec<_> = routed()
        .map(|sample| StreamSeed {
            cell: sample.cell,
            label: WATERSHED_NODATA,
            order: 0,
        })
        .collect();
    let links = solve_links(
        grid,
        routed(),
        |cell, routed| !routed && samples.binary_search_by_key(&cell, |s| s.cell).is_err(),
        options,
        |i, _, label, order| {
            seeds[i].label = label;
            seeds[i].order = order;
        },
    )?;
    Ok((links, seeds))
}

fn solve_links(
    grid: Grid,
    samples: impl Iterator<Item = SparseSample>,
    terminal: impl Fn(usize, bool) -> bool,
    options: StreamOptions<'_>,
    seed: impl FnMut(usize, usize, i32, i16),
) -> Result<Vec<StreamLink>, String> {
    if options.ranks == 0 || options.ranks > i32::MAX as u32 {
        return Err("emulated rank count must be between 1 and 2147483647".into());
    }
    if options.spacing.len() != 1 && options.spacing.len() != grid.height() {
        return Err("StreamNet spacing must contain one pair or one pair per row".into());
    }
    let count = samples.size_hint().1.unwrap_or(0);
    let mut lookup = HashMap::with_capacity(count);
    let mut nodes = Vec::with_capacity(count);
    for sample in samples {
        if nodes.len() == NONE as usize {
            return Err("too many stream cells for compact StreamNet graph indices".into());
        }
        let cell = sample.cell;
        let (x, y) = options.geometry.center(grid, cell);
        lookup.insert(cell, nodes.len() as u32);
        nodes.push(Node {
            cell,
            direction: sample.direction,
            terminal: false,
            downstream: NONE,
            first_inflow: NONE,
            next_inflow: NONE,
            pending: 0,
            link: NONE,
            border_link: NONE,
            outlet_id: sample.outlet_id,
            point: StreamCoord {
                x,
                y,
                distance_to_outlet: 0.0,
                elevation: sample.elevation,
                contributing_area: (f64::from(sample.area) * options.cell_area) as f32,
            },
        });
    }
    for i in 0..nodes.len() {
        let cell = nodes[i].cell;
        let Some(next) = grid.neighbor(cell, cell % grid.width(), usize::from(nodes[i].direction))
        else {
            nodes[i].terminal = true;
            continue;
        };
        let downstream = lookup.get(&next).copied();
        nodes[i].terminal = terminal(next, downstream.is_some());
        if let Some(j) = downstream {
            let j = j as usize;
            nodes[i].downstream = j as u32;
            nodes[i].next_inflow = nodes[j].first_inflow;
            nodes[j].first_inflow = i as u32;
            nodes[j].pending += 1;
        }
    }
    drop(lookup);
    distances(grid, &mut nodes, options.spacing)?;
    ranks::emulate(grid, &mut nodes, options, seed)
}

fn distances(grid: Grid, nodes: &mut [Node], spacing: &[(f64, f64)]) -> Result<(), String> {
    let mut stack = Vec::new();
    let mut visited = 0;
    for terminal in 0..nodes.len() {
        if nodes[terminal].downstream != NONE {
            continue;
        }
        stack.push(terminal);
        while let Some(i) = stack.pop() {
            visited += 1;
            let distance = nodes[i].point.distance_to_outlet;
            let mut inflow = nodes[i].first_inflow;
            while inflow != NONE {
                let node = &mut nodes[inflow as usize];
                let code = node.direction;
                let row = if spacing.len() == 1 {
                    0
                } else {
                    node.cell / grid.width()
                };
                let (dx, dy) = spacing[row];
                let step = match code {
                    1 | 5 => dx,
                    3 | 7 => dy,
                    _ => (dx * dx + dy * dy).sqrt(),
                };
                node.point.distance_to_outlet = (f64::from(distance) + step) as f32;
                stack.push(inflow as usize);
                inflow = node.next_inflow;
            }
        }
    }
    if visited != nodes.len() {
        return Err("StreamNet flow directions contain a stream cycle".into());
    }
    Ok(())
}

const UNSET: i32 = i32::MIN;
const VISITING: i32 = i32::MIN + 2;

fn label_watersheds(grid: Grid, direction: &[u8], source: &[u8], single: bool, labels: &mut [i32]) {
    let downstream = |cell: usize| {
        let code = direction[cell] as usize;
        if source[cell] == 0 && (1..=8).contains(&code) {
            grid.neighbor(cell, cell % grid.width(), code)
        } else {
            None
        }
    };
    for start in 0..labels.len() {
        if labels[start] != UNSET {
            continue;
        }
        let mut cell = start;
        let label = loop {
            match labels[cell] {
                UNSET => {
                    labels[cell] = VISITING;
                    if let Some(next) = downstream(cell) {
                        if single && source[next] > 0 {
                            break 1;
                        }
                        cell = next;
                    } else {
                        break WATERSHED_NODATA;
                    }
                }
                VISITING => break WATERSHED_NODATA,
                label => break label,
            }
        };
        // Retrace the path in place, avoiding a full-size stack for long flows.
        cell = start;
        while labels[cell] == VISITING {
            labels[cell] = label;
            let Some(next) = downstream(cell) else { break };
            cell = next;
        }
    }
}
