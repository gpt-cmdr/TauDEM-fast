// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};
use std::process::Command;

use taudem_fast::threshold::STREAM_NODATA;
use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterWriteOptions, TiffSample,
    Window, open_raster_lazy,
};

const WIDTH: usize = 35;
const HEIGHT: usize = 29;

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn float_raster(dir: &Path, name: &str, data: &[f32], nodata: f32) {
    let raster = Raster::new(RasterConfig {
        cols: WIDTH,
        rows: HEIGHT,
        bands: 1,
        x_min: 500_000.0,
        y_min: 4_000_000.0,
        cell_size: 10.0,
        nodata: f64::from(nodata),
        data_type: DataType::F32,
        ..Default::default()
    });
    let mut writer = GeoTiffWriter::create(
        dir.join(name).to_str().unwrap(),
        &RasterDataset::new(raster, true),
        &RasterWriteOptions::default(),
    )
    .unwrap();
    writer.write_rows_slice(data, HEIGHT, None).unwrap();
    writer.finish().unwrap();
}

fn read<T: TiffSample + Default>(dir: &Path, name: &str, dtype: DataType, nodata: f64) -> Vec<T> {
    let raster = open_raster_lazy(dir.join(name).to_str().unwrap()).unwrap();
    assert_eq!(raster.band_data_type(1), dtype);
    assert_eq!(raster.band_nodata(1), Some(nodata));
    assert_eq!((raster.width(), raster.height()), (WIDTH, HEIGHT));
    let mut data = vec![T::default(); WIDTH * HEIGHT];
    raster
        .read_geotiff_samples_into(Window::new(0, 0, WIDTH, HEIGHT), 1, None, &mut data)
        .unwrap();
    data
}

fn streams(dir: &Path, name: &str) -> Vec<i16> {
    read(dir, name, DataType::I16, f64::from(STREAM_NODATA))
}

fn areas(dir: &Path, name: &str) -> Vec<u32> {
    read::<f32>(dir, name, DataType::F32, -1.0)
        .into_iter()
        .map(f32::to_bits)
        .collect()
}

fn run(dir: &Path, mode: &str, args: &[&str]) {
    let result = Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args)
        .args(["--mode", mode, "--tile-size", "17", "--max-memory", "128M"])
        .env("RAYON_NUM_THREADS", "3")
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn threshold_uses_float_cutoff_and_raw_mask_in_both_modes() {
    let dir = directory("threshold-cli");
    let count = WIDTH * HEIGHT;
    let make = |values: &[f32]| {
        values
            .iter()
            .copied()
            .cycle()
            .take(count)
            .collect::<Vec<_>>()
    };
    float_raster(
        &dir,
        "ssa.tif",
        &make(&[1.0, 2.0, 3.0, 0.5, -1.0, -0.999999, f32::NAN]),
        -1.0,
    );
    // Positive mask nodata still passes the >= 0 check.
    float_raster(
        &dir,
        "mask.tif",
        &make(&[9999.0, -1.0, 0.0, 0.0, 1.0, 1.0, 1.0]),
        9999.0,
    );
    let expected = [1, 0, 1, 0, STREAM_NODATA, STREAM_NODATA, 0];
    for mode in ["in-memory", "tiled"] {
        run(
            &dir,
            mode,
            &[
                "threshold",
                "-ssa",
                "ssa.tif",
                "-src",
                "src.tif",
                "-thresh",
                "1.0000000000000002",
                "-mask",
                "mask.tif",
            ],
        );
        assert!(
            streams(&dir, "src.tif")
                .iter()
                .enumerate()
                .all(|(i, &v)| v == expected[i % expected.len()])
        );
    }
}

#[test]
fn fused_pipeline_emits_both_areas_and_thresholds_the_primary_area() {
    let dir = directory("pipeline-streams");
    let dem: Vec<f32> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).map(move |x| (y * 5 + x) as f32))
        .collect();
    float_raster(&dir, "dem.tif", &dem, -9999.0);
    run(
        &dir,
        "in-memory",
        &[
            "pipeline",
            "-z",
            "dem.tif",
            "-ad8",
            "checked.tif",
            "-p",
            "p.tif",
        ],
    );
    run(
        &dir,
        "in-memory",
        &["aread8", "-p", "p.tif", "-ad8", "unchecked.tif", "-nc"],
    );
    let checked = areas(&dir, "checked.tif");
    let unchecked = areas(&dir, "unchecked.tif");
    assert_ne!(checked, unchecked);
    run(
        &dir,
        "in-memory",
        &[
            "threshold",
            "-ssa",
            "checked.tif",
            "-src",
            "expected.tif",
            "-thresh",
            "2",
        ],
    );
    let expected = streams(&dir, "expected.tif");
    for mode in ["in-memory", "tiled"] {
        run(
            &dir,
            mode,
            &[
                "pipeline", "-z", "dem.tif", "-ad8", "ad8.tif", "--ad8-nc", "nc.tif", "-src",
                "src.tif", "-thresh", "2",
            ],
        );
        assert_eq!(areas(&dir, "ad8.tif"), checked);
        assert_eq!(areas(&dir, "nc.tif"), unchecked);
        assert_eq!(streams(&dir, "src.tif"), expected);
        // The primary grid can feed Threshold without writing an area TIFF.
        run(
            &dir,
            mode,
            &[
                "pipeline", "-z", "dem.tif", "--ad8-nc", "nc.tif", "-src", "src.tif", "-thresh",
                "2",
            ],
        );
        assert_eq!(areas(&dir, "nc.tif"), unchecked);
        assert_eq!(streams(&dir, "src.tif"), expected);
    }
}
