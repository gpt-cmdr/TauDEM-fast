// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast delineate`: its products are the same bytes in memory and
//! tiled (several tile sizes, checked and `-nc`), equal the separate
//! commands' native rasters, and need a CRS that preserves area.

use std::path::{Path, PathBuf};
use std::process::Command;

use terrio::raster::CrsInfo;
use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterWriteOptions, TiffSample,
    Window, open_raster_lazy,
};

const WIDTH: usize = 700;
const HEIGHT: usize = 613;
const DEM_NODATA: f32 = -9999.0;

const PRODUCTS: [&str; 8] = [
    "filled_dem.tif",
    "flow_direction.tif",
    "flow_accumulation_sqmi.tif",
    "edge_contamination.tif",
    "subcatchments.geoparquet",
    "streams.geoparquet",
    "outlets.geoparquet",
    "qa.json",
];

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tilted surface with noise, pits, a plateau across tile seams,
/// terraces, a nodata frame on two sides and a nodata hole.
fn dem() -> Vec<f32> {
    let mut z = vec![0.0f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let hash =
                ((x as u64 * 0x9E37_79B9) ^ (y as u64 * 0x85EB_CA6B)).wrapping_mul(0xC2B2_AE35);
            let noise = (hash >> 40) as f32 / (1u64 << 24) as f32;
            let mut v = 0.02 * x as f32 + 0.015 * y as f32 + 0.6 * noise;
            if (100..260).contains(&x) && (80..300).contains(&y) {
                v = 9.0;
            }
            if (400..520).contains(&x) && (350..520).contains(&y) {
                v = (v * 0.25).round();
            }
            if x < 3 || y + 4 >= HEIGHT || ((300..330).contains(&x) && (200..240).contains(&y)) {
                v = DEM_NODATA;
            }
            z[y * WIDTH + x] = v;
        }
    }
    z
}

fn write_dem(dir: &Path) -> PathBuf {
    write_dem_at(dir, 26915, 500_000.0, 4_000_000.0)
}

fn write_dem_at(dir: &Path, epsg: u32, x_min: f64, y_min: f64) -> PathBuf {
    let raster = Raster::new(RasterConfig {
        cols: WIDTH,
        rows: HEIGHT,
        bands: 1,
        x_min,
        y_min,
        cell_size: 10.0,
        nodata: f64::from(DEM_NODATA),
        data_type: DataType::F32,
        crs: CrsInfo::from_epsg(epsg),
        ..Default::default()
    });
    let path = dir.join("dem.tif");
    let mut writer = GeoTiffWriter::create(
        path.to_str().unwrap(),
        &RasterDataset::new(raster, true),
        &RasterWriteOptions::default(),
    )
    .unwrap();
    writer.write_rows_slice(&dem(), HEIGHT, None).unwrap();
    writer.finish().unwrap();
    path
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args)
        .env("RAYON_NUM_THREADS", "3")
        .current_dir(dir)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let result = run(dir, args);
    assert!(
        result.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8_lossy(&result.stdout).into_owned()
}

fn samples<T: TiffSample + Default>(path: &Path) -> Vec<T> {
    let raster = open_raster_lazy(path.to_str().unwrap()).unwrap();
    let mut data = vec![T::default(); WIDTH * HEIGHT];
    raster
        .read_geotiff_samples_into(Window::new(0, 0, WIDTH, HEIGHT), 1, None, &mut data)
        .unwrap();
    data
}

fn same_raster<T: TiffSample + Default + PartialEq + std::fmt::Debug>(a: &Path, b: &Path) {
    let (ra, rb) = (
        open_raster_lazy(a.to_str().unwrap()).unwrap(),
        open_raster_lazy(b.to_str().unwrap()).unwrap(),
    );
    assert_eq!(ra.band_nodata(1), rb.band_nodata(1), "{}", b.display());
    assert_eq!(
        ra.band_data_type(1),
        rb.band_data_type(1),
        "{}",
        b.display()
    );
    assert!(
        samples::<T>(a) == samples::<T>(b),
        "{} differs from {}",
        b.display(),
        a.display()
    );
}

fn same_float_bits(a: &Path, b: &Path) {
    let bits = |p: &Path| -> Vec<u32> { samples::<f32>(p).iter().map(|v| v.to_bits()).collect() };
    assert!(
        bits(a) == bits(b),
        "{} differs from {}",
        b.display(),
        a.display()
    );
}

#[test]
fn tiled_products_equal_in_memory_and_separate_commands() {
    let dir = directory("delineate_modes");
    let dem = write_dem(&dir);
    let dem = dem.to_str().unwrap();
    for nc in [false, true] {
        let tag = if nc { "nc" } else { "checked" };
        let mut common = vec![
            "delineate",
            "-z",
            dem,
            "--thresh",
            "300",
            "--emulate-ranks",
            "4",
        ];
        if nc {
            common.push("--no-edge-check");
        }
        let memory = format!("{tag}_memory");
        let natives = format!("{tag}_memory_native");
        let mut args = common.clone();
        args.extend(["--out", &memory, "--write-native-rasters", &natives]);
        args.extend(["--mode", "in-memory", "--receipt-json", "receipt.json"]);
        ok(&dir, &args);
        let receipt: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("receipt.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["mode"], "in-memory");
        assert_eq!(receipt["parameters"]["emulate_ranks"], 4);
        assert!(receipt["counts"]["links"].as_u64().unwrap() > 10);
        assert_eq!(
            receipt["inputs"]["dem"]["sha256"].as_str().unwrap().len(),
            64
        );
        for name in PRODUCTS {
            assert!(dir.join(&memory).join(name).exists(), "{name}");
        }
        for (tile, budget) in [("32", "64M"), ("100", "128M")] {
            let tiled = format!("{tag}_tiled_{tile}");
            let tiled_natives = format!("{tiled}_native");
            let mut args = common.clone();
            args.extend(["--out", &tiled, "--write-native-rasters", &tiled_natives]);
            args.extend([
                "--mode",
                "tiled",
                "--tile-size",
                tile,
                "--max-memory",
                budget,
            ]);
            ok(&dir, &args);
            for name in PRODUCTS {
                assert!(
                    std::fs::read(dir.join(&memory).join(name)).unwrap()
                        == std::fs::read(dir.join(&tiled).join(name)).unwrap(),
                    "{tiled}/{name} differs from in memory"
                );
            }
            for name in ["stream_tree.dat", "stream_coordinates.dat", "streams.shp"] {
                assert!(
                    std::fs::read(dir.join(&natives).join(name)).unwrap()
                        == std::fs::read(dir.join(&tiled_natives).join(name)).unwrap(),
                    "{tiled_natives}/{name}"
                );
            }
            for name in [
                "filled_dem.tif",
                "d8_slope.tif",
                "d8_area_cells.tif",
                "d8_area_checked.tif",
            ] {
                same_float_bits(
                    &dir.join(&natives).join(name),
                    &dir.join(&tiled_natives).join(name),
                );
            }
            for name in ["d8.tif", "stream_mask.tif", "original_strahler_order.tif"] {
                same_raster::<i16>(
                    &dir.join(&natives).join(name),
                    &dir.join(&tiled_natives).join(name),
                );
            }
            same_raster::<i32>(
                &dir.join(&natives).join("catchment_labels.tif"),
                &dir.join(&tiled_natives).join("catchment_labels.tif"),
            );
        }

        // The separate commands give the same native rasters.
        let separate = dir.join(format!("{tag}_separate"));
        std::fs::create_dir_all(&separate).unwrap();
        let s = |name: &str| separate.join(name).to_string_lossy().into_owned();
        let mut pipeline = vec![
            "pipeline".to_string(),
            "-z".into(),
            dem.into(),
            "-fel".into(),
            s("fel.tif"),
            "-p".into(),
            s("p.tif"),
            "-sd8".into(),
            s("sd8.tif"),
            "-ad8".into(),
            s("ad8.tif"),
            "-src".into(),
            s("src.tif"),
            "-thresh".into(),
            "300".into(),
            "--mode".into(),
            "in-memory".into(),
        ];
        if nc {
            pipeline.push("-nc".into());
        }
        ok(
            &dir,
            &pipeline.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        ok(
            &dir,
            &[
                "streamnet",
                "-fel",
                &s("fel.tif"),
                "-p",
                &s("p.tif"),
                "-ad8",
                &s("ad8.tif"),
                "-src",
                &s("src.tif"),
                "-ord",
                &s("ord.tif"),
                "-tree",
                &s("tree.dat"),
                "-coord",
                &s("coord.dat"),
                "-net",
                &s("net.shp"),
                "-w",
                &s("w.tif"),
                "--emulate-ranks",
                "4",
            ],
        );
        let n = |name: &str| dir.join(&natives).join(name);
        same_float_bits(&separate.join("fel.tif"), &n("filled_dem.tif"));
        same_float_bits(&separate.join("sd8.tif"), &n("d8_slope.tif"));
        same_float_bits(&separate.join("ad8.tif"), &n("d8_area_cells.tif"));
        same_raster::<i16>(&separate.join("p.tif"), &n("d8.tif"));
        same_raster::<i16>(&separate.join("src.tif"), &n("stream_mask.tif"));
        same_raster::<i16>(&separate.join("ord.tif"), &n("original_strahler_order.tif"));
        same_raster::<i32>(&separate.join("w.tif"), &n("catchment_labels.tif"));
        for (a, b) in [
            ("tree.dat", "stream_tree.dat"),
            ("coord.dat", "stream_coordinates.dat"),
            ("net.shp", "streams.shp"),
            ("net.dbf", "streams.dbf"),
        ] {
            assert!(
                std::fs::read(separate.join(a)).unwrap() == std::fs::read(n(b)).unwrap(),
                "{b}"
            );
        }
    }
}

#[test]
fn stream_area_converts_like_fim_commander() {
    let dir = directory("delineate_threshold");
    let dem = write_dem(&dir);
    let dem = dem.to_str().unwrap();
    // execute_taudem: spacing = abs(a) * (metres_per_unit / 0.3048), and
    // 0.03 sq mi of 10 m cells is about 777 cells.
    let stdout = ok(
        &dir,
        &[
            "delineate",
            "-z",
            dem,
            "--out",
            "sqmi",
            "--stream-area-sqmi",
            "0.03",
            "--receipt-json",
            "receipt.json",
        ],
    );
    let spacing = 10.0 * (1.0 / 0.3048);
    let expected = 0.03 * 5280.0f64 * 5280.0 / (spacing * spacing);
    let receipt: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("receipt.json")).unwrap()).unwrap();
    let text = receipt["parameters"]["threshold_cells_text"]
        .as_str()
        .unwrap();
    assert_eq!(text.parse::<f64>().unwrap(), expected, "{stdout}");
    assert_eq!(
        receipt["parameters"]["threshold_cells_f32"]
            .as_f64()
            .unwrap(),
        f64::from(text.parse::<f32>().unwrap())
    );
    assert_eq!(receipt["parameters"]["emulate_ranks"], 8);

    let both = run(
        &dir,
        &[
            "delineate",
            "-z",
            dem,
            "--out",
            "x",
            "--thresh",
            "100",
            "--stream-area-sqmi",
            "1",
        ],
    );
    assert!(!both.status.success());
}

/// Web Mercator gives 2.2 times the area at 47.6 N, and would move every stream
/// threshold in square miles. `edge-qa` only counts cells, so it still runs.
#[test]
fn web_mercator_is_refused_where_areas_are_written() {
    let refused = |dir: &Path, args: &str| {
        let output = run(dir, &args.split_whitespace().collect::<Vec<_>>());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args} succeeded");
        assert!(
            message.contains(
                "CRS_OR_UNITS_UNVERIFIED: 'WGS 84 / Pseudo-Mercator' does not preserve area here"
            ),
            "{args}: {message}"
        );
    };
    let utm = directory("delineate_utm");
    write_dem(&utm);
    let dir = directory("delineate_web_mercator");
    write_dem_at(&dir, 3857, -13_614_000.0, 6_041_000.0);
    for args in [
        "--thresh 300",
        "--thresh 300 --mode tiled --tile-size 100",
        "--stream-area-sqmi 0.03",
        "--thresh 300 --flow-direction-method dinfinity",
    ] {
        refused(&dir, &format!("delineate -z dem.tif --out out {args}"));
        assert!(!dir.join("out").exists(), "{args}");
    }

    for dir in [&dir, &utm] {
        for args in [
            "pipeline -z dem.tif -fel fel.tif -p p.tif -ad8 ad8.tif -src src.tif -thresh 300",
            "streamnet -fel fel.tif -p p.tif -ad8 ad8.tif -src src.tif -ord ord.tif \
             -tree tree.dat -coord coord.dat -net net.shp -w w.tif",
            "edge-qa -fel fel.tif -checked ad8.tif -qa edge.json",
        ] {
            ok(dir, &args.split_whitespace().collect::<Vec<_>>());
        }
    }
    let edge = |dir: &Path| std::fs::read_to_string(dir.join("edge.json")).unwrap();
    assert!(edge(&utm).contains("contaminated"), "{}", edge(&utm));
    assert_eq!(edge(&dir), edge(&utm));

    let polygonize = "polygonize -w w.tif -fel fel.tif -checked ad8.tif -net net.shp -o polygons";
    refused(&dir, polygonize);
    assert!(!dir.join("polygons/subcatchments.geoparquet").exists());
    ok(&utm, &polygonize.split_whitespace().collect::<Vec<_>>());
}

/// Nearer the pole than its latitude of true scale, a polar stereographic CRS
/// makes areas too small: 0.955 times at 80 N.
#[test]
fn areas_that_are_too_small_are_refused_too() {
    let dir = directory("delineate_polar");
    write_dem_at(&dir, 3413, 0.0, -1_087_000.0);
    for threshold in ["--stream-area-sqmi 0.03", "--thresh 300"] {
        let args = format!("delineate -z dem.tif --out out {threshold}");
        let output = run(&dir, &args.split_whitespace().collect::<Vec<_>>());
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args} succeeded");
        assert!(message.contains("planar area is 0.95"), "{args}: {message}");
        assert!(!dir.join("out").exists(), "{args}");
    }
}

#[test]
fn dinfinity_tiled_matches_in_memory_and_keeps_d8_network() {
    let dir = directory("delineate_dinfinity");
    write_dem(&dir);
    let common = [
        "delineate",
        "-z",
        "dem.tif",
        "--thresh",
        "300",
        "--no-edge-check",
        "--flow-direction-method",
        "dinfinity",
    ];
    for (mode, tile) in [("in-memory", "100"), ("tiled", "64"), ("tiled", "100")] {
        let out = format!("{mode}-{tile}");
        let native = format!("{out}-native");
        let mut args = common.to_vec();
        args.extend([
            "--mode",
            mode,
            "--tile-size",
            tile,
            "--max-memory",
            "256M",
            "--out",
            &out,
            "--write-native-rasters",
            &native,
        ]);
        ok(&dir, &args);
        if mode == "tiled" {
            for name in PRODUCTS {
                assert_eq!(
                    std::fs::read(dir.join("in-memory-100").join(name)).unwrap(),
                    std::fs::read(dir.join(&out).join(name)).unwrap(),
                    "{out}/{name}"
                );
            }
            for name in [
                "dinf.tif",
                "dinf_slope.tif",
                "dinf_area.tif",
                "dinf_area_checked.tif",
            ] {
                same_float_bits(
                    &dir.join("in-memory-100-native").join(name),
                    &dir.join(&native).join(name),
                );
            }
        }
    }
    ok(
        &dir,
        &[
            "delineate",
            "-z",
            "dem.tif",
            "--thresh",
            "300",
            "--no-edge-check",
            "--out",
            "d8",
            "--write-native-rasters",
            "d8-native",
            "--mode",
            "in-memory",
        ],
    );
    same_raster::<i32>(
        &dir.join("d8-native/catchment_labels.tif"),
        &dir.join("in-memory-100-native/catchment_labels.tif"),
    );
    for name in ["stream_tree.dat", "streams.shp"] {
        assert_eq!(
            std::fs::read(dir.join("d8-native").join(name)).unwrap(),
            std::fs::read(dir.join("in-memory-100-native").join(name)).unwrap(),
        );
    }

    let filled = "in-memory-100-native/filled_dem.tif";
    ok(
        &dir,
        &[
            "dinfflowdir",
            "-fel",
            filled,
            "-ang",
            "angle.tif",
            "-slp",
            "slope.tif",
            "--mode",
            "tiled",
            "--tile-size",
            "100",
            "--max-memory",
            "256M",
        ],
    );
    same_float_bits(
        &dir.join("angle.tif"),
        &dir.join("in-memory-100-native/dinf.tif"),
    );
    same_float_bits(
        &dir.join("slope.tif"),
        &dir.join("in-memory-100-native/dinf_slope.tif"),
    );

    for mode in ["in-memory", "tiled"] {
        let checked = format!("{mode}-weighted.tif");
        let unchecked = format!("{mode}-weighted-nc.tif");
        ok(
            &dir,
            &[
                "areadinf",
                "-ang",
                "angle.tif",
                "-wg",
                filled,
                "-sca",
                &checked,
                "--sca-nc",
                &unchecked,
                "--mode",
                mode,
                "--tile-size",
                "64",
                "--max-memory",
                "256M",
            ],
        );
    }
    for suffix in ["-weighted.tif", "-weighted-nc.tif"] {
        same_float_bits(
            &dir.join(format!("in-memory{suffix}")),
            &dir.join(format!("tiled{suffix}")),
        );
    }
}
