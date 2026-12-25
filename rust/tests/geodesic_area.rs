// SPDX-License-Identifier: GPL-3.0-only
//! `areadinf` and `streamnet` on geographic grids: the default warns and keeps
//! TauDEM's areas, `--geodesic-area` gives each cell its true WGS84 area. On a
//! projected grid that does not preserve area the default warns too, and what
//! needs true areas is refused.

use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use taudem_fast::ANGLE_NODATA;
use terrio::raster::CrsInfo;
use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterElement,
    RasterWriteOptions, Window, open_raster_lazy,
};

const EAST: f32 = 0.0;
const SOUTH: f32 = (1.5 * PI) as f32;
const MODES: [&str; 2] = ["--mode in-memory", "--mode tiled --tile-size 17"];

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A north-up grid with its top-left corner at `(west, north)`.
#[derive(Clone, Copy)]
struct Frame {
    epsg: Option<u32>,
    width: usize,
    height: usize,
    west: f64,
    north: f64,
    dx: f64,
    dy: f64,
    /// Rotation terms of the geotransform.
    skew: f64,
}

/// An EPSG:4326 grid of 100 rows over `span` degrees centred on 45 N.
fn geographic(span: f64) -> Frame {
    let size = span / 100.0;
    Frame {
        epsg: Some(4326),
        width: 20,
        height: 100,
        west: -90.0,
        north: 45.0 + span / 2.0,
        dx: size,
        dy: size,
        skew: 0.0,
    }
}

/// 10 m cells of a projected CRS that preserves area where they lie.
const UTM: Frame = Frame {
    epsg: Some(32615),
    width: 20,
    height: 100,
    west: 500_000.0,
    north: 4_000_000.0,
    dx: 10.0,
    dy: 10.0,
    skew: 0.0,
};

/// The same cells at 47.6 N in Web Mercator, which gives 2.2 times the area.
const WEB_MERCATOR: Frame = Frame {
    epsg: Some(3857),
    west: -13_614_000.0,
    north: 6_051_000.0,
    ..UTM
};

impl Frame {
    fn write<T: RasterElement>(&self, path: PathBuf, data_type: DataType, nodata: f64, data: &[T]) {
        let raster = Raster::new(RasterConfig {
            cols: self.width,
            rows: self.height,
            bands: 1,
            cell_size: self.dx,
            nodata,
            data_type,
            crs: self.epsg.map(CrsInfo::from_epsg).unwrap_or_default(),
            ..Default::default()
        });
        let mut header = RasterDataset::new(raster, true);
        header.set_geo_transform([
            self.west, self.dx, self.skew, self.north, self.skew, -self.dy,
        ]);
        let mut writer = GeoTiffWriter::create(
            path.to_str().unwrap(),
            &header,
            &RasterWriteOptions::default(),
        )
        .unwrap();
        writer.write_rows_slice(data, self.height, None).unwrap();
        writer.finish().unwrap();
    }

    fn cells(&self) -> usize {
        self.width * self.height
    }

    fn angles(&self, dir: &Path, angles: &[f32]) {
        let nodata = f64::from(ANGLE_NODATA);
        self.write(dir.join("ang.tif"), DataType::F32, nodata, angles);
    }

    /// The ellipsoidal area of a cell of `row`, from the closed form for a
    /// zone between two parallels.
    fn true_area(&self, row: usize) -> f64 {
        let (a, b) = (6_378_137.0f64, 6_356_752.314_245_179f64);
        let e = (1.0 - (b / a).powi(2)).sqrt();
        let q = |latitude: f64| {
            let s = latitude.to_radians().sin();
            s / (1.0 - (e * s).powi(2)) + (e * s).atanh() / e
        };
        let north = self.north - row as f64 * self.dy;
        self.dx.to_radians() * b * b / 2.0 * (q(north) - q(north - self.dy))
    }

    /// The true east-west size of a cell at the centre of `row`.
    fn true_width(&self, row: usize) -> f64 {
        let (a, b) = (6_378_137.0f64, 6_356_752.314_245_179f64);
        let latitude = (self.north - (row as f64 + 0.5) * self.dy).to_radians();
        let e2 = 1.0 - (b / a).powi(2);
        let radius = a / (1.0 - e2 * latitude.sin().powi(2)).sqrt();
        radius * latitude.cos() * self.dx.to_radians()
    }
}

fn run(dir: &Path, args: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args.split_whitespace())
        .env("RAYON_NUM_THREADS", "3")
        .current_dir(dir)
        .output()
        .unwrap()
}

/// Runs a command that must succeed and returns stderr.
fn ok(dir: &Path, args: &str) -> String {
    let output = run(dir, args);
    let message = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{args}: {message}");
    message
}

fn refused(dir: &Path, args: &str, reason: &str) {
    let output = run(dir, args);
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{args} succeeded");
    assert!(message.contains(reason), "{args}: {message}");
}

fn assert_warns(message: &str) {
    assert_eq!(message.lines().count(), 1, "{message}");
    for text in [
        "warning: geographic CRS",
        "--geodesic-area",
        "projected DEM",
    ] {
        assert!(message.contains(text), "{message}");
    }
}

fn read(path: PathBuf) -> Vec<f32> {
    let raster = open_raster_lazy(path.to_str().unwrap()).unwrap();
    let (width, height) = (raster.width(), raster.height());
    let mut data = vec![0.0; width * height];
    raster
        .read_geotiff_samples_into(Window::new(0, 0, width, height), 1, None, &mut data)
        .unwrap();
    data
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Flow due south and due east on 1 and 10 degrees of latitude.
#[test]
fn areadinf_gives_true_areas_on_request() {
    for span in [1.0, 10.0] {
        let frame = geographic(span);
        let dir = directory(&format!("geodesic-areadinf-{span}"));
        let (width, height) = (frame.width, frame.height);
        for (name, angle) in [("south", SOUTH), ("east", EAST)] {
            frame.angles(&dir, &vec![angle; frame.cells()]);
            let mut outputs = Vec::new();
            for mode in MODES {
                let args = format!("areadinf -ang ang.tif -nc {mode}");
                assert_warns(&ok(&dir, &format!("{args} -sca legacy.tif")));
                let quiet = ok(&dir, &format!("{args} -sca true.tif --geodesic-area"));
                assert_eq!(quiet, "");
                outputs.push([
                    bits(&read(dir.join("legacy.tif"))),
                    bits(&read(dir.join("true.tif"))),
                ]);
            }
            assert_eq!(outputs[0], outputs[1], "tiled {name}");
            let sample = |product: usize, row: usize, col: usize| {
                f64::from(f32::from_bits(outputs[0][product][row * width + col]))
            };
            let mut upstream = 0.0;
            for row in 0..height {
                upstream += frame.true_area(row);
                let dx = frame.true_width(row);
                let (area, across) = if name == "south" {
                    (upstream, dx)
                } else {
                    (5.0 * frame.true_area(row), frame.true_area(row) / dx)
                };
                let error = sample(1, row, 4) * across / area - 1.0;
                assert!(error.abs() < 2.0e-6, "{span} {name} row {row}: {error}");
            }
            let last = height - 1;
            let ratio = sample(0, last, 4) / sample(1, last, 4);
            println!("{span} degrees, {name}: default / true = {ratio:.4}");
            match (name, span) {
                ("south", 1.0) => assert!((0.700..0.720).contains(&ratio), "{ratio}"),
                ("south", _) => assert!((0.700..0.775).contains(&ratio), "{ratio}"),
                _ => assert!((0.99..1.01).contains(&ratio), "{ratio}"),
            }
        }
    }
}

/// Edge checking, both outputs at once and the fused command agree.
#[test]
fn areadinf_outputs_and_pipeline_agree() {
    let frame = geographic(10.0);
    let dir = directory("geodesic-products");
    let dem: Vec<f32> = (0..frame.cells())
        .map(|i| {
            let (x, y) = ((i % frame.width) as f32, (i / frame.width) as f32);
            // A rough hill, so that the edge does not drain inwards.
            5000.0 - 40.0 * (x - 9.3).hypot((y - 48.2) / 5.0) + ((i * 7919) % 13) as f32
        })
        .collect();
    frame.write(dir.join("dem.tif"), DataType::F32, -9999.0, &dem);
    let quiet = ok(
        &dir,
        "pipeline --dinf -z dem.tif -ang ang.tif -sca fused.tif --sca-nc fused_nc.tif \
         --geodesic-area",
    );
    assert_eq!(quiet, "");
    assert_warns(&ok(&dir, "pipeline --dinf -z dem.tif -sca default.tif"));
    assert_eq!(ok(&dir, "pipeline --dinf -z dem.tif -ang ang.tif"), "");
    let checked = bits(&read(dir.join("fused.tif")));
    let unchecked = bits(&read(dir.join("fused_nc.tif")));
    assert_ne!(checked, unchecked);
    assert_ne!(checked, bits(&read(dir.join("default.tif"))));
    for mode in MODES {
        let args = format!("areadinf -ang ang.tif --geodesic-area {mode}");
        ok(&dir, &format!("{args} -sca both.tif --sca-nc both_nc.tif"));
        ok(&dir, &format!("{args} -sca one.tif"));
        ok(&dir, &format!("{args} -sca one_nc.tif -nc"));
        for name in ["both.tif", "one.tif"] {
            assert!(bits(&read(dir.join(name))) == checked, "{mode} {name}");
        }
        for name in ["both_nc.tif", "one_nc.tif"] {
            assert!(bits(&read(dir.join(name))) == unchecked, "{mode} {name}");
        }
    }
}

const STREAM: &str = "streamnet -fel fel.tif -p p.tif -ad8 ad8.tif -src src.tif -ord ord.tif \
                      -tree tree.dat -coord coord.dat -net net.shp -w w.tif";

/// Every row drains east into the last column, which drains south.
fn stream_inputs(frame: Frame, dir: &Path) {
    let (width, cells) = (frame.width, frame.cells());
    let last = width - 1;
    let p: Vec<i16> = (0..cells)
        .map(|i| if i % width == last { 7 } else { 1 })
        .collect();
    let count: Vec<f32> = (0..cells)
        .map(|i| match i % width {
            col if col == last => ((i / width + 1) * width) as f32,
            col => (col + 1) as f32,
        })
        .collect();
    let src: Vec<i16> = count.iter().map(|&n| i16::from(n >= 3.0)).collect();
    let fel: Vec<f32> = (0..cells)
        .map(|i| 9000.0 - (i / width) as f32 - (i % width) as f32)
        .collect();
    frame.write(dir.join("p.tif"), DataType::I16, -32768.0, &p);
    frame.write(dir.join("ad8.tif"), DataType::F32, -1.0, &count);
    frame.write(dir.join("src.tif"), DataType::I16, -32768.0, &src);
    frame.write(dir.join("fel.tif"), DataType::F32, -9999.0, &fel);
}

/// `(column, row, contributing area)` of every point of coord.dat.
fn stream_points(frame: Frame, dir: &Path) -> Vec<(usize, usize, f64)> {
    let text = std::fs::read_to_string(dir.join("coord.dat")).unwrap();
    text.lines()
        .map(|line| {
            let v: Vec<f64> = line
                .split_whitespace()
                .map(|v| v.parse().unwrap())
                .collect();
            let col = ((v[0] - frame.west) / frame.dx - 0.5).round() as usize;
            let row = ((frame.north - v[1]) / frame.dy - 0.5).round() as usize;
            (col, row, v[4])
        })
        .collect()
}

#[test]
fn streamnet_gives_true_areas_on_request() {
    for (span, legacy_error) in [(1.0, 0.0087), (10.0, 0.099)] {
        let frame = geographic(span);
        let dir = directory(&format!("geodesic-streamnet-{span}"));
        stream_inputs(frame, &dir);
        let truth = |col: usize, row: usize| {
            if col == frame.width - 1 {
                frame.width as f64 * (0..=row).map(|r| frame.true_area(r)).sum::<f64>()
            } else {
                (col + 1) as f64 * frame.true_area(row)
            }
        };
        let worst = |dir: &Path| {
            let points = stream_points(frame, dir);
            assert!(points.len() > 1000);
            points
                .into_iter()
                .map(|(col, row, area)| (area / truth(col, row) - 1.0).abs())
                .fold(0.0, f64::max)
        };
        assert_warns(&ok(&dir, STREAM));
        let before = worst(&dir);
        assert!((before - legacy_error).abs() < 0.0021 * span, "{before}");
        assert_eq!(ok(&dir, &format!("{STREAM} --geodesic-area")), "");
        let after = worst(&dir);
        assert!(after < 1.0e-6, "{after}");
        println!("{span} degrees: worst area error {before:.6} by default, {after:.1e} true");
    }
}

/// An area raster that is not the cell count of `-p` has no true area.
#[test]
fn streamnet_refuses_other_areas() {
    let frame = geographic(1.0);
    let dir = directory("geodesic-streamnet-refusal");
    stream_inputs(frame, &dir);
    let mut count = read(dir.join("ad8.tif"));
    // Edge contamination keeps TauDEM's negative area.
    count[5 * frame.width + 4] = -1.0;
    frame.write(dir.join("ad8.tif"), DataType::F32, -1.0, &count);
    ok(&dir, &format!("{STREAM} --geodesic-area"));
    let points = stream_points(frame, &dir);
    let &(.., area) = points.iter().find(|p| (p.0, p.1) == (4, 5)).unwrap();
    assert!(area < 0.0);

    count[7 * frame.width + 4] = 2.5;
    frame.write(dir.join("ad8.tif"), DataType::F32, -1.0, &count);
    ok(&dir, STREAM);
    let reason = "column 4, row 7 -ad8 is 2.5 and -p gives 5";
    refused(&dir, &format!("{STREAM} --geodesic-area"), reason);
}

/// On a projected CRS that preserves area the option changes nothing and
/// nothing warns.
#[test]
fn projected_grids_are_unchanged() {
    let dir = directory("geodesic-projected");
    for dy in [10.0, 14.0] {
        let frame = Frame { dy, ..UTM };
        let angles: Vec<f32> = (0..frame.cells())
            .map(|i| 4.2 + ((i * 7919) % 100) as f32 * 0.02)
            .collect();
        frame.angles(&dir, &angles);
        for mode in MODES {
            let args = format!("areadinf -ang ang.tif {mode}");
            assert_eq!(ok(&dir, &format!("{args} -sca a.tif")), "");
            assert_eq!(ok(&dir, &format!("{args} -sca b.tif --geodesic-area")), "");
            let same =
                |a, b| std::fs::read(dir.join(a)).unwrap() == std::fs::read(dir.join(b)).unwrap();
            assert!(same("a.tif", "b.tif"), "{mode}");
        }
        stream_inputs(frame, &dir);
        let outputs = |args: &str| {
            assert_eq!(ok(&dir, args), "");
            [
                "coord.dat",
                "tree.dat",
                "net.dbf",
                "net.shp",
                "w.tif",
                "ord.tif",
            ]
            .map(|name| std::fs::read(dir.join(name)).unwrap())
        };
        assert!(outputs(STREAM) == outputs(&format!("{STREAM} --geodesic-area")));
    }
}

/// Elsewhere the default still writes TauDEM's planar areas, with a warning,
/// and `--geodesic-area` does not pass them off as true ones.
#[test]
fn projected_grids_that_distort_area() {
    let warns = |message: &str| {
        assert_eq!(message.lines().count(), 1, "{message}");
        for text in [
            "warning: 'WGS 84 / Pseudo-Mercator' does not preserve area here",
            "planar area is 2.2028 to 2.2033 times ground area",
            "As in C++ TauDEM",
        ] {
            assert!(message.contains(text), "{message}");
        }
    };
    let reason = "--geodesic-area: CRS_OR_UNITS_UNVERIFIED: 'WGS 84 / Pseudo-Mercator' \
                  does not preserve area here";
    let (dir, utm) = (
        directory("distorted-web-mercator"),
        directory("distorted-utm"),
    );
    let dem: Vec<f32> = (0..UTM.cells()).map(|i| 5000.0 - i as f32).collect();
    for (frame, dir) in [(WEB_MERCATOR, &dir), (UTM, &utm)] {
        frame.angles(dir, &vec![SOUTH; frame.cells()]);
        frame.write(dir.join("dem.tif"), DataType::F32, -9999.0, &dem);
        stream_inputs(frame, dir);
    }
    let sca = "-ang ang.tif -sca sca.tif";
    for args in [
        format!("areadinf {sca} -nc {}", MODES[0]),
        format!("areadinf {sca} -nc {}", MODES[1]),
        "pipeline --dinf -z dem.tif -sca sca.tif".into(),
    ] {
        warns(&ok(&dir, &args));
        assert_eq!(ok(&utm, &args), "");
        let areas = bits(&read(dir.join("sca.tif")));
        assert_eq!(areas, bits(&read(utm.join("sca.tif"))), "{args}");
        std::fs::remove_file(dir.join("sca.tif")).unwrap();
        refused(&dir, &format!("{args} --geodesic-area"), reason);
        assert!(!dir.join("sca.tif").exists(), "{args}");
    }
    // Without a planar area there is nothing to warn about.
    for args in [
        format!("areadinf {sca} -wg ad8.tif"),
        "pipeline --dinf -z dem.tif -ang ang.tif".into(),
        "pipeline -z dem.tif -ad8 d8.tif".into(),
    ] {
        assert_eq!(ok(&dir, &args), "", "{args}");
    }

    warns(&ok(&dir, STREAM));
    assert_eq!(ok(&utm, STREAM), "");
    let areas = |frame, dir| stream_points(frame, dir).into_iter().map(|p| p.2);
    assert!(areas(WEB_MERCATOR, &dir).eq(areas(UTM, &utm)));
    refused(&dir, &format!("{STREAM} --geodesic-area"), reason);
}

/// Every file in `dir` with its bytes.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| (path.clone(), std::fs::read(path).unwrap()))
        .collect();
    files.sort();
    files
}

/// `pipeline --dinf` refuses an area before its first output: an empty folder
/// stays empty, and no part of an earlier result is replaced.
#[test]
fn pipeline_refuses_an_area_before_it_writes() {
    let outputs = "-fel fel.tif -slp slp.tif -ang ang.tif";
    let past_a_pole = Frame {
        north: 90.004,
        ..geographic(1.0)
    };
    for (frame, reason) in [
        (WEB_MERCATOR, "does not preserve area here"),
        (Frame { epsg: None, ..UTM }, "projected CRS is required"),
        (past_a_pole, "past a pole"),
    ] {
        for area in [
            "-sca sca.tif",
            "-sca sca.tif -nc",
            "--sca-nc nc.tif",
            "-sca sca.tif --sca-nc nc.tif",
        ] {
            let dir = directory("dinf-refusal");
            for (name, frame) in [("good.tif", UTM), ("bad.tif", frame)] {
                let dem: Vec<f32> = (0..frame.cells()).map(|i| 5000.0 - i as f32).collect();
                frame.write(dir.join(name), DataType::F32, -9999.0, &dem);
            }
            let args = format!("pipeline --dinf --geodesic-area {outputs} {area} -z");
            let before = files(&dir);
            refused(&dir, &format!("{args} bad.tif"), reason);
            assert!(files(&dir) == before, "{reason}: {area} wrote a file");

            ok(&dir, &format!("{args} good.tif"));
            let before = files(&dir);
            assert!(before.len() >= 6, "{} files", before.len());
            refused(&dir, &format!("{args} bad.tif"), reason);
            assert!(files(&dir) == before, "{reason}: {area} changed a file");

            // The angles alone have no area to refuse.
            let args = format!("pipeline --dinf --geodesic-area {outputs} -z bad.tif");
            assert_eq!(ok(&dir, &args), "", "{reason}");
        }
    }
}

/// Without the option there is one warning, whichever areas are written.
#[test]
fn pipeline_warns_once_about_an_area() {
    let dir = directory("dinf-warning");
    for (frame, text) in [
        (WEB_MERCATOR, "does not preserve area here"),
        (geographic(1.0), "warning: geographic CRS"),
    ] {
        let dem: Vec<f32> = (0..frame.cells()).map(|i| 5000.0 - i as f32).collect();
        frame.write(dir.join("dem.tif"), DataType::F32, -9999.0, &dem);
        for area in [
            "-sca sca.tif",
            "--sca-nc nc.tif",
            "-sca sca.tif --sca-nc nc.tif",
        ] {
            let args = format!("pipeline --dinf -z dem.tif -fel fel.tif -ang ang.tif {area}");
            let message = ok(&dir, &args);
            assert_eq!(message.lines().count(), 1, "{area}: {message}");
            assert!(message.contains(text), "{area}: {message}");
        }
    }
}

#[test]
fn single_cells_and_nodata_grids() {
    let dir = directory("geodesic-corners");
    let single = Frame {
        width: 1,
        height: 1,
        ..geographic(1.0)
    };
    for mode in ["--mode in-memory", "--mode tiled --tile-size 16"] {
        let args = format!("areadinf -ang ang.tif -sca sca.tif --geodesic-area {mode}");
        for (angle, width) in [
            (SOUTH, single.true_width(0)),
            (EAST, single.true_area(0) / single.true_width(0)),
            (-1.0, single.true_width(0)),
        ] {
            single.angles(&dir, &[angle]);
            ok(&dir, &format!("{args} -nc"));
            let sca = f64::from(read(dir.join("sca.tif"))[0]);
            assert!((sca * width / single.true_area(0) - 1.0).abs() < 1.0e-6);
            ok(&dir, &args);
            assert_eq!(read(dir.join("sca.tif")), [-1.0]);
        }
        for frame in [single, geographic(1.0)] {
            frame.angles(&dir, &vec![ANGLE_NODATA; frame.cells()]);
            ok(&dir, &format!("{args} -nc"));
            assert!(read(dir.join("sca.tif")).iter().all(|&v| v == -1.0));
        }
    }
    for frame in [single, geographic(1.0)] {
        let cells = frame.cells();
        stream_inputs(frame, &dir);
        frame.write(
            dir.join("p.tif"),
            DataType::I16,
            -32768.0,
            &vec![i16::MIN; cells],
        );
        frame.write(
            dir.join("ad8.tif"),
            DataType::F32,
            -1.0,
            &vec![-1.0f32; cells],
        );
        ok(&dir, &format!("{STREAM} --geodesic-area"));
        assert_eq!(std::fs::read(dir.join("coord.dat")).unwrap(), b"");
    }
}

#[test]
fn unusable_requests_are_refused() {
    let dir = directory("geodesic-refusals");
    let frame = geographic(1.0);
    frame.angles(&dir, &vec![SOUTH; frame.cells()]);
    let dinf = "areadinf -ang ang.tif -sca sca.tif --geodesic-area";
    refused(
        &dir,
        &format!("{dinf} -wg ang.tif"),
        "cannot be used with -wg",
    );
    refused(
        &dir,
        "pipeline -z ang.tif --geodesic-area",
        "requires --dinf",
    );
    refused(
        &dir,
        "aread8 -p p.tif -ad8 a.tif --geodesic-area",
        "unknown option",
    );
    // Weights replace the cell width, so there is nothing to warn about.
    frame.write(
        dir.join("wg.tif"),
        DataType::F32,
        -1.0,
        &vec![2.0f32; frame.cells()],
    );
    for mode in MODES {
        let args = format!("areadinf -ang ang.tif -sca sca.tif -wg wg.tif {mode}");
        assert_eq!(ok(&dir, &args), "");
        for (frame, reason) in [
            (
                Frame {
                    epsg: None,
                    ..frame
                },
                "a geographic or projected CRS is required",
            ),
            (
                Frame {
                    north: 91.0,
                    ..frame
                },
                "past a pole",
            ),
            (
                // Cell centres are inside 90 degrees, the top edge is not.
                Frame {
                    north: 90.004,
                    ..frame
                },
                "past a pole",
            ),
            (
                Frame {
                    skew: 0.001,
                    ..frame
                },
                "north-up grid",
            ),
            (
                // NTF (Paris): grads, with the prime meridian in degrees.
                Frame {
                    epsg: Some(4807),
                    ..frame
                },
                "not in degrees",
            ),
        ] {
            let other = directory("geodesic-refusals-crs");
            frame.angles(&other, &vec![SOUTH; frame.cells()]);
            refused(&other, &format!("{dinf} {mode}"), reason);
            assert!(!other.join("sca.tif").exists());
        }
    }
}

/// One cell area for all rows is as wrong in `pipeline` as in `streamnet`.
#[test]
fn pipeline_warns_about_one_cell_area() {
    let dir = directory("geodesic-cell-area-sqft");
    let distorted = "warning: 'WGS 84 / Pseudo-Mercator' does not preserve area here: \
                     flow_accumulation_sqmi gives every cell --cell-area-sqft 1000, but true \
                     cell areas on this grid are 488.5";
    for (frame, area, warning) in [
        (geographic(1.0), 1000, Some("warning: geographic CRS")),
        (UTM, 1000, None),
        (WEB_MERCATOR, 1000, Some(distorted)),
        // 1076.4 square feet of plane, 2.2 times the ground.
        (WEB_MERCATOR, 489, None),
    ] {
        let dem: Vec<f32> = (0..frame.cells()).map(|i| 5000.0 - i as f32).collect();
        frame.write(dir.join("dem.tif"), DataType::F32, -9999.0, &dem);
        for mode in MODES {
            let args = format!("pipeline -z dem.tif --cog-dir cog --cell-area-sqft {area} {mode}");
            let message = ok(&dir, &args);
            let warns = warning.is_some();
            assert_eq!(message.contains("--cell-area-sqft"), warns, "{message}");
            assert_eq!(message.lines().count(), usize::from(warns), "{message}");
            assert!(message.contains(warning.unwrap_or("")), "{message}");
        }
    }
}

/// No single cell area is right on a distorted grid, so the error does not ask
/// for one, and it comes before any output.
#[test]
fn pipeline_refuses_square_miles_on_a_distorted_grid() {
    let dir = directory("distorted-cog-dir");
    WEB_MERCATOR.write(
        dir.join("dem.tif"),
        DataType::F32,
        -9999.0,
        &vec![1.0f32; WEB_MERCATOR.cells()],
    );
    for mode in MODES {
        let args = format!("pipeline -z dem.tif -fel fel.tif --cog-dir cog {mode}");
        let output = run(&dir, &args);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{mode}");
        assert!(message.contains("does not preserve area here"), "{message}");
        assert!(!message.contains("--cell-area-sqft"), "{message}");
        assert!(!dir.join("cog").exists() && !dir.join("fel.tif").exists());
    }
}
