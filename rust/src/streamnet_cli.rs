// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::HashMap, fs::File, io::BufWriter, path::Path, time::Instant};

use crate::{
    Timings,
    io::{Product, Raster, Result, write},
};
use taudem_fast::{
    Grid,
    geodesic::upstream_d8,
    profile,
    streamnet::{
        StreamGeometry, StreamOptions, StreamSample, WATERSHED_NODATA, stream_cells, streamnet,
        write_shapefile, write_tree_and_coords,
    },
};

pub fn run(options: &HashMap<&str, &str>, timings: &mut Timings) -> Result<u64> {
    let ranks = options
        .get("--emulate-ranks")
        .map_or(Ok(1), |value| value.parse::<u32>())?;
    if ranks == 0 || ranks > i32::MAX as u32 {
        return Err("--emulate-ranks must be between 1 and 2147483647".into());
    }
    let net = Path::new(options["-net"]);
    if !net
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("shp"))
    {
        return Err("-net requires a .shp path".into());
    }
    let start = Instant::now();
    let span = profile::span("streamnet.read");
    let mut source_raster = Raster::open(options["-src"])?;
    let grid = source_raster.grid()?;
    let mut direction_raster = Raster::open(options["-p"])?;
    let mut filled = Raster::open(options["-fel"])?;
    let mut area = Raster::open(options["-ad8"])?;
    for (flag, raster) in [
        ("-p", &direction_raster),
        ("-fel", &filled),
        ("-ad8", &area),
    ] {
        source_raster
            .check_threshold_mask(raster)
            .map_err(|error| format!("{flag} does not match -src: {error}"))?;
    }
    let direction = direction_raster.directions()?;
    let mut source = Vec::with_capacity(grid.cells());
    let nodata = source_raster.nodata().round() as i16;
    source_raster.read_stripes(|stripe| {
        source.extend((0..stripe.len()).map(|i| {
            let sample = stripe.get_f64(i).round() as i16;
            if sample == nodata {
                0
            } else {
                sample.clamp(0, 2) as u8
            }
        }));
    })?;
    let mut samples: Vec<_> = stream_cells(&direction, &source)
        .map(|cell| StreamSample {
            cell: cell as u32,
            elevation: 0.0,
            area: 0.0,
            outlet_id: None,
        })
        .collect();
    sample_raster(&mut filled, &mut samples, |sample, z| sample.elevation = z)?;
    sample_raster(&mut area, &mut samples, |sample, z| sample.area = z)?;
    let spacing = direction_raster.spacing()?;
    let source_spacing = source_raster.spacing()?;
    let (dx, dy) = source_spacing[if source_spacing.len() == 1 {
        0
    } else {
        grid.height() / 2
    }];
    let mut cell_area = dx * dy;
    let true_cells = source_raster.area_cells(
        options.contains_key("--geodesic-area"),
        |rows: &[(f64, f64)]| {
            let share = |(x, y): (f64, f64)| x * y / cell_area;
            let areas = || rows.iter().copied().map(share);
            format!(
                "geographic CRS: as in C++ TauDEM, StreamNet gives every cell the area of the \
                 middle row's cell, but the true cell areas on this grid are {:.4} to {:.4} \
                 times it. Use --geodesic-area for true WGS84 cell areas, or a projected DEM.",
                areas().fold(f64::INFINITY, f64::min),
                areas().fold(0.0, f64::max)
            )
        },
    )?;
    if let Some(cells) = true_cells {
        true_areas(
            grid,
            &direction,
            &cells,
            area.nodata(),
            cell_area,
            &mut samples,
        )?;
        cell_area = 1.0;
    }
    let geometry = StreamGeometry {
        transform: filled.header.geo_transform(),
        geographic: source_raster.header.crs().is_geographic(),
    };
    drop(span);
    timings.read += start.elapsed();

    let start = Instant::now();
    let span = profile::span("streamnet.solve");
    let network = streamnet(
        grid,
        &direction,
        &source,
        &samples,
        StreamOptions {
            ranks,
            single_watershed: options.contains_key("-sw"),
            geometry,
            spacing: &spacing,
            cell_area,
        },
    )?;
    drop(span);
    drop((direction, source, samples));
    timings.add("StreamNet", start.elapsed());

    let start = Instant::now();
    let _span = profile::span("streamnet.write");
    let order = |row: usize, values: &mut [i16]| {
        let start = row * grid.width();
        values.copy_from_slice(&network.order[start..start + values.len()]);
    };
    write(
        options["-ord"],
        &area.header,
        Product::ShortRows(&order, i16::MIN),
    )?;
    write(
        options["-w"],
        &area.header,
        Product::Int(&network.labels, WATERSHED_NODATA),
    )?;
    write_tree_and_coords(
        BufWriter::new(File::create(options["-tree"])?),
        BufWriter::new(File::create(options["-coord"])?),
        &network.links,
    )?;
    let wkt = source_raster.header.crs().to_wkt1_strict();
    write_shapefile(net, &network.links, wkt.as_deref())?;
    timings.write += start.elapsed();
    profile::count("streamnet.links", network.links.len() as u64);
    Ok(grid.cells() as u64)
}

/// An infinite or NaN area is nodata only when that is the raster's nodata.
fn is_nodata(area: f32, nodata: f32) -> bool {
    area == nodata || (area - nodata).abs() < 1.0e-5 || (area.is_nan() && nodata.is_nan())
}

/// Whether an AreaD8 sample can be the Float32 sum of `count` cells. Sums are
/// exact up to 2^24. Beyond, small inflows can round to nothing or to twice
/// their size, but the sum stays between 2^24 and twice the count.
fn is_count(area: f32, count: u32) -> bool {
    const EXACT: u32 = 1 << 24;
    if count <= EXACT {
        area == count as f32
    } else {
        area.is_finite() && area >= EXACT as f32 && area <= 2.0 * count as f32
    }
}

/// Replaces the AreaD8 cell counts of `samples` by the true areas in square
/// metres upstream along `direction`. A nodata count keeps the value C++
/// StreamNet gives it, nodata times `cell_area`.
fn true_areas(
    grid: Grid,
    direction: &[u8],
    cells: &[(f64, f64)],
    nodata: f32,
    cell_area: f64,
    samples: &mut [StreamSample],
) -> Result<()> {
    let (count, area) = upstream_d8(grid, direction, cells);
    for sample in samples {
        let cell = sample.cell as usize;
        let (given, count) = (sample.area, count[cell]);
        sample.area = if is_nodata(given, nodata) {
            (f64::from(given) * cell_area) as f32
        } else if is_count(given, count) {
            area[cell] as f32
        } else {
            return Err(format!(
                "--geodesic-area sums cell areas along -p, so -ad8 must be the cell count of the \
                 same -p, without weights or outlets: at column {}, row {} -ad8 is {given} and -p \
                 gives {count}",
                cell % grid.width(),
                cell / grid.width()
            )
            .into());
        };
    }
    Ok(())
}

fn sample_raster(
    raster: &mut Raster,
    samples: &mut [StreamSample],
    mut set: impl FnMut(&mut StreamSample, f32),
) -> Result<()> {
    let mut start = 0;
    let mut next = samples.iter_mut().peekable();
    if next.peek().is_none() {
        return Ok(());
    }
    raster.read_stripes(|stripe| {
        let end = start + stripe.len();
        while next.peek().is_some_and(|s| (s.cell as usize) < end) {
            let sample = next.next().unwrap();
            set(sample, stripe.get_f64(sample.cell as usize - start) as f32);
        }
        start = end;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_samples_are_nodata_counts_or_refused() {
        assert!(is_nodata(-1.0, -1.0) && is_nodata(-1.000_001, -1.0));
        assert!(is_nodata(f32::NAN, f32::NAN));
        for area in [1.0, f32::NAN, f32::INFINITY] {
            assert!(!is_nodata(area, -1.0), "{area}");
        }
        assert!(is_count(5.0, 5) && !is_count(5.5, 5) && !is_count(f32::NAN, 5));
        let limit = (1u32 << 24) as f32;
        assert!(is_count(limit, 1 << 24) && !is_count(limit - 1.0, 1 << 24));
        for (area, count, expected) in [
            (limit, 20_000_000, true),
            (2.0e7, 20_000_000, true),
            (4.0e7, 20_000_000, true),
            (limit - 1.0, 20_000_000, false),
            (4.1e7, 20_000_000, false),
            (f32::INFINITY, 20_000_000, false),
            (f32::NAN, 20_000_000, false),
        ] {
            assert_eq!(is_count(area, count), expected, "{area}");
        }
    }
}
