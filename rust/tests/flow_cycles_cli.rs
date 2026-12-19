// SPDX-License-Identifier: GPL-3.0-only
//! `aread8` and `areadinf` refuse flow directions that go in circles, in
//! memory and tiled, instead of writing nodata there with exit code 0.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterElement, RasterWriteOptions,
};

const WIDTH: usize = 40;
const HEIGHT: usize = 30;
/// Cells on the two cycles of [`codes`].
const ON_CYCLES: &str = "38 cells";
const FIRST: &str = "column 3, row 3";

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Flow to the east everywhere except, when `cyclic`, a pair of cells that
/// drain to each other and a ring of 36 cells across 17-cell tiles.
fn codes(cyclic: bool) -> Vec<i16> {
    let mut p = vec![1i16; WIDTH * HEIGHT];
    if cyclic {
        p[3 * WIDTH + 4] = 5;
        let (left, right, top, bottom) = (10, 20, 10, 18);
        for x in left..right {
            p[top * WIDTH + x] = 1;
            p[bottom * WIDTH + x + 1] = 5;
        }
        for y in top..bottom {
            p[y * WIDTH + right] = 7;
            p[(y + 1) * WIDTH + left] = 3;
        }
    }
    p
}

fn write<T: RasterElement>(path: &Path, data_type: DataType, nodata: f64, data: &[T]) {
    let raster = Raster::new(RasterConfig {
        cols: WIDTH,
        rows: HEIGHT,
        bands: 1,
        x_min: 500_000.0,
        y_min: 4_000_000.0,
        cell_size: 10.0,
        nodata,
        data_type,
        ..Default::default()
    });
    let mut writer = GeoTiffWriter::create(
        path.to_str().unwrap(),
        &RasterDataset::new(raster, true),
        &RasterWriteOptions::default(),
    )
    .unwrap();
    writer.write_rows_slice(data, HEIGHT, None).unwrap();
    writer.finish().unwrap();
}

fn run(dir: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args.split(' '))
        .env("RAYON_NUM_THREADS", "3")
        .current_dir(dir)
        .output()
        .unwrap()
}

fn check(dir: &Path, command: &str, output: &str) {
    for options in [
        "",
        " -nc",
        " --mode tiled --tile-size 17",
        " -nc --mode tiled --tile-size 17",
    ] {
        let good = run(
            dir,
            &format!("{command} good.tif {output} good_out.tif{options}"),
        );
        let message = String::from_utf8_lossy(&good.stderr);
        assert!(good.status.success(), "{command}{options}: {message}");

        let bad = run(
            dir,
            &format!("{command} bad.tif {output} bad_out.tif{options}"),
        );
        let message = String::from_utf8_lossy(&bad.stderr);
        assert!(!bad.status.success(), "{command}{options} accepted a cycle");
        for text in ["contain a cycle", ON_CYCLES, FIRST] {
            assert!(message.contains(text), "{command}{options}: {message}");
        }
        assert!(
            !dir.join("bad_out.tif").exists(),
            "{command}{options} left an output"
        );
    }
}

#[test]
fn aread8_refuses_a_cycle() {
    let dir = directory("cycle_d8");
    let nodata = f64::from(i16::MIN);
    write(&dir.join("good.tif"), DataType::I16, nodata, &codes(false));
    write(&dir.join("bad.tif"), DataType::I16, nodata, &codes(true));
    check(&dir, "aread8 -p", "-ad8");
}

#[test]
fn areadinf_refuses_a_cycle() {
    let dir = directory("cycle_dinf");
    let angles = |cyclic| -> Vec<f32> {
        let radians = |code: i16| f64::from(code - 1) * std::f64::consts::FRAC_PI_4;
        codes(cyclic).iter().map(|&c| radians(c) as f32).collect()
    };
    let nodata = f64::from(taudem_fast::ANGLE_NODATA);
    write(&dir.join("good.tif"), DataType::F32, nodata, &angles(false));
    write(&dir.join("bad.tif"), DataType::F32, nodata, &angles(true));
    check(&dir, "areadinf -ang", "-sca");
}
