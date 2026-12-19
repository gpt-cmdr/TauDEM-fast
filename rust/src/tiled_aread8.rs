// SPDX-License-Identifier: GPL-3.0-only
//! `aread8 --mode tiled`: AreaD8 from a GeoTIFF of D8 codes to a GeoTIFF of
//! areas through [`taudem_fast::area_tiled`], within `--max-memory`.

use std::time::{Duration, Instant};

use taudem_fast::SCALAR_NODATA;
use taudem_fast::area_tiled::{
    AreaOptions, AreaPlan, DirectionSource, TiledAreaOptions, TiledAreaStats,
    area_d8_tiled_outputs, plan,
};
use taudem_fast::tiling::{self, ExecutionOptions, HaloWindow, TileCache, TileId, WriterStats};

use crate::io::{Raster, Result, TileReader, tile_writer};

pub struct Outcome {
    pub cells: u64,
    pub open: Duration,
    pub compute: Duration,
    pub write: Duration,
    pub plan: AreaPlan,
    pub stats: TiledAreaStats,
    pub writer: WriterStats,
    pub unchecked_writer: Option<WriterStats>,
}

/// D8 codes read tile by tile from a GeoTIFF, converted as
/// `Raster::directions` converts whole rasters.
struct GeoTiffDirections<'a>(TileReader<'a>);

impl DirectionSource for GeoTiffDirections<'_> {
    fn read_halo(
        &self,
        _id: TileId,
        halo: &HaloWindow,
        buffer: &mut Vec<u8>,
    ) -> tiling::Result<()> {
        self.0.codes_halo(halo, buffer)
    }
}

pub fn run(
    p_path: &str,
    ad8_path: &str,
    nc_path: Option<&str>,
    area: AreaOptions,
    execution: &ExecutionOptions,
) -> Result<Outcome> {
    let start = Instant::now();
    let mut raster = Raster::open(p_path)?;
    let (width, height) = raster.dimensions();
    let threads = tiling::workers::threads();
    // Caller-buffer reads of non-byte codes convert from a native window
    // (2 bytes per cell for TauDEM's Int16 directions).
    let area = area.with_dual_output(nc_path.is_some());
    let plan = plan(
        width,
        height,
        execution,
        raster.block_size(),
        threads,
        &area,
        2,
    )?;
    let create = |path| {
        tile_writer::<f32>(
            path,
            &raster.header,
            &plan.spec,
            f64::from(SCALAR_NODATA),
            2 * threads,
        )
        .map_err(|error| format!("writing {path}: {error}"))
    };
    let writer = create(ad8_path)?;
    let unchecked_writer = nc_path.map(create).transpose()?;
    let cache = TileCache::new(execution.cache_config(plan.cache_bytes));
    let source = GeoTiffDirections(raster.tile_reader()?);
    let open = start.elapsed();

    let start = Instant::now();
    let sink = writer.sink();
    let unchecked_sink = unchecked_writer.as_ref().map(|writer| writer.sink());
    let emit_unchecked =
        |_, rect, data: &[f32]| unchecked_sink.as_ref().unwrap().submit_region(rect, data);
    let stats = area_d8_tiled_outputs(
        &plan.spec,
        &source,
        &TiledAreaOptions {
            area,
            workers: plan.workers,
            cache: Some(cache),
        },
        &|_, rect, data| sink.submit_region(rect, data),
        unchecked_sink.as_ref().map(|_| &emit_unchecked as _),
    );
    drop((sink, unchecked_sink));
    let stats = match stats {
        Ok(stats) => stats,
        Err(error) => {
            // Do not leave a file that looks like a result.
            writer.abandon();
            let _ = std::fs::remove_file(ad8_path);
            if let (Some(writer), Some(path)) = (unchecked_writer, nc_path) {
                writer.abandon();
                let _ = std::fs::remove_file(path);
            }
            return Err(format!("aread8: {error}").into());
        }
    };
    let compute = start.elapsed();
    let start = Instant::now();
    let writer = writer
        .finish()
        .map_err(|error| format!("writing {ad8_path}: {error}"))?;
    let unchecked_writer = unchecked_writer
        .map(|writer| {
            writer
                .finish()
                .map_err(|error| format!("writing {}: {error}", nc_path.unwrap()))
        })
        .transpose()?;
    Ok(Outcome {
        cells: width as u64 * height as u64,
        open,
        compute,
        write: start.elapsed(),
        plan,
        stats,
        writer,
        unchecked_writer,
    })
}
