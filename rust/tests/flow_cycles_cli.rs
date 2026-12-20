// SPDX-License-Identifier: GPL-3.0-only
//! `aread8`, `areadinf` and `dinfdistdown` refuse flow directions that go in
//! circles, in memory and tiled, instead of writing nodata there with exit
//! code 0.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterElement,
    RasterWriteOptions, Window, open_raster_lazy,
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

fn angles(cyclic: bool) -> Vec<f32> {
    let radians = |code: i16| f64::from(code - 1) * std::f64::consts::FRAC_PI_4;
    codes(cyclic).iter().map(|&c| radians(c) as f32).collect()
}

#[test]
fn areadinf_refuses_a_cycle() {
    let dir = directory("cycle_dinf");
    let nodata = f64::from(taudem_fast::ANGLE_NODATA);
    write(&dir.join("good.tif"), DataType::F32, nodata, &angles(false));
    write(&dir.join("bad.tif"), DataType::F32, nodata, &angles(true));
    check(&dir, "areadinf -ang", "-sca");
}

/// `dinfdistdown` evaluates a cell once every cell it drains to is done, so
/// it cannot evaluate the cells on a cycle or the cells that drain into one.
/// In [`angles`] those are the 5 cells of row 3 west of column 5, the ring
/// of 36 cells, the 63 cells inside it and the 90 cells west of it.
const UPSTREAM_OF_CYCLES: &str = "194 cells";
const FIRST_UPSTREAM: &str = "column 0, row 3";

/// The stream is the east column in rows 0 to 14. Rows 15 to 29 drain off
/// the east edge without meeting it, and column 0 of row 0 off the north
/// edge: valid paths whose distance is nodata, not cycles.
fn streams() -> Vec<f32> {
    (0..WIDTH * HEIGHT)
        .map(|i| f32::from(i % WIDTH == WIDTH - 1 && i / WIDTH < 15))
        .collect()
}

fn read(path: &Path) -> Vec<f32> {
    let raster = open_raster_lazy(path.to_str().unwrap()).unwrap();
    let mut data = vec![0f32; WIDTH * HEIGHT];
    raster
        .read_geotiff_samples_into(Window::new(0, 0, WIDTH, HEIGHT), 1, None, &mut data)
        .unwrap();
    data
}

#[test]
fn dinfdistdown_refuses_a_cycle() {
    let dir = directory("cycle_distdown");
    let nodata = f64::from(taudem_fast::ANGLE_NODATA);
    let off_edge = |cyclic| {
        let mut a = angles(cyclic);
        a[0] = std::f32::consts::FRAC_PI_2;
        a
    };
    write(
        &dir.join("good.tif"),
        DataType::F32,
        nodata,
        &off_edge(false),
    );
    write(&dir.join("bad.tif"), DataType::F32, nodata, &off_edge(true));
    write(&dir.join("src.tif"), DataType::F32, -1.0, &streams());
    let fel: Vec<f32> = (0..WIDTH * HEIGHT)
        .map(|i| 100.0 - (i % WIDTH) as f32)
        .collect();
    write(&dir.join("fel.tif"), DataType::F32, -9999.0, &fel);
    write(
        &dir.join("wg.tif"),
        DataType::F32,
        -9999.0,
        &vec![2.0f32; WIDTH * HEIGHT],
    );
    let modes = [
        "",
        " --mode tiled --tile-size 17",
        // The in-memory estimate (over 48 MiB) exceeds the budget.
        " --mode auto --max-memory 40M --tile-size 16",
    ];
    for method in [
        "ave h", "max h", "min h", "ave v", "max p", "min s", "ave s",
    ] {
        for extra in ["", " -nc", " -wg wg.tif", " -nc -wg wg.tif"] {
            let mut in_memory: Option<Vec<u32>> = None;
            for mode in modes {
                let options = format!(" -m {method} -fel fel.tif{extra}{mode}");
                let good = run(
                    &dir,
                    &format!("dinfdistdown -ang good.tif -src src.tif -dd good_out.tif{options}"),
                );
                let message = String::from_utf8_lossy(&good.stderr);
                assert!(good.status.success(), "{options}: {message}");
                if mode.contains("auto") {
                    let said = String::from_utf8_lossy(&good.stdout);
                    assert!(said.contains("Mode: tiled"), "{options}: {said}");
                }
                let distance = read(&dir.join("good_out.tif"));
                let bits: Vec<u32> = distance.iter().map(|d| d.to_bits()).collect();
                match &in_memory {
                    None => in_memory = Some(bits),
                    Some(expected) => {
                        assert!(bits == *expected, "{options} differs from in memory")
                    }
                }
                let nodata = taudem_fast::distdown::DISTANCE_NODATA;
                for (i, &d) in distance.iter().enumerate() {
                    let reaches_stream = i / WIDTH < 15 && i != 0;
                    if !extra.contains("-nc") {
                        assert_eq!(d != nodata, reaches_stream, "{options}: cell {i} = {d}");
                    } else if reaches_stream {
                        assert_ne!(d, nodata, "{options}: cell {i}");
                    }
                }

                let bad = run(
                    &dir,
                    &format!("dinfdistdown -ang bad.tif -src src.tif -dd bad_out.tif{options}"),
                );
                let message = String::from_utf8_lossy(&bad.stderr);
                assert!(
                    !bad.status.success(),
                    "dinfdistdown{options} accepted a cycle"
                );
                for text in ["contain a cycle", UPSTREAM_OF_CYCLES, FIRST_UPSTREAM] {
                    assert!(message.contains(text), "dinfdistdown{options}: {message}");
                }
                assert!(
                    !dir.join("bad_out.tif").exists(),
                    "dinfdistdown{options} left an output"
                );
            }
        }
    }
}

#[test]
fn dinfdistdown_in_memory_mode_refuses_an_oversized_raster() {
    let dir = directory("distdown_budget");
    write(&dir.join("ang.tif"), DataType::F32, -9999.0, &angles(false));
    write(&dir.join("src.tif"), DataType::F32, -1.0, &streams());
    let out = run(
        &dir,
        "dinfdistdown -ang ang.tif -src src.tif -dd out.tif --mode in-memory --max-memory 40M",
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(message.contains("--mode tiled"), "{message}");
    assert!(!dir.join("out.tif").exists());
}

#[test]
fn dinfdistdown_tiled_refuses_a_budget_too_small_for_its_plan() {
    let dir = directory("distdown_tiny_budget");
    write(&dir.join("ang.tif"), DataType::F32, -9999.0, &angles(false));
    write(&dir.join("src.tif"), DataType::F32, -1.0, &streams());
    let out = run(
        &dir,
        "dinfdistdown -ang ang.tif -src src.tif -dd out.tif --mode tiled --max-memory 1M",
    );
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "accepted a 1 MiB budget");
    assert!(message.contains("--max-memory is too small"), "{message}");
    assert!(!dir.join("out.tif").exists());
}
