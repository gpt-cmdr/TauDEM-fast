// SPDX-License-Identifier: GPL-3.0-only
//! Georeferencing beside the GeoTIFF (`.tfw`, `.aux.xml`), as GDAL writes it
//! with `PROFILE=BASELINE`: every tool gives the same bytes as with the
//! georeferencing in the GeoTIFF's tags (issue #14).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use terrio::raster::CrsInfo;
use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterWriteOptions,
    open_raster_lazy,
};

/// 10 m cells with the top-left corner at (500000, 1800000).
const TRANSFORM: [f64; 6] = [500_000.0, 10.0, 0.0, 1_800_000.0, 0.0, -10.0];
const WORLD: &str = "10.0\n0.0\n0.0\n-10.0\n500005.0\n1799995.0\n";

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A Float32 EPSG:5070 raster georeferenced by its own tags.
fn write_raster(path: &Path, width: usize, height: usize, value: impl Fn(usize, usize) -> f32) {
    let raster = Raster::new(RasterConfig {
        cols: width,
        rows: height,
        bands: 1,
        x_min: TRANSFORM[0],
        y_min: TRANSFORM[3] - 10.0 * height as f64,
        cell_size: 10.0,
        nodata: -9999.0,
        data_type: DataType::F32,
        crs: CrsInfo::from_epsg(5070),
        ..Default::default()
    });
    let data: Vec<f32> = (0..width * height)
        .map(|i| value(i % width, i / width))
        .collect();
    let mut writer = GeoTiffWriter::create(
        path.to_str().unwrap(),
        &RasterDataset::new(raster, true),
        &RasterWriteOptions::default(),
    )
    .unwrap();
    writer.write_rows_slice(&data, height, None).unwrap();
    writer.finish().unwrap();
}

/// Copies a little-endian classic TIFF without its georeferencing: the GeoTIFF
/// tags get unused numbers, still in ascending order, so that readers skip
/// them. Pixels, data type and nodata stay as they are.
fn copy_without_geotags(from: &Path, to: &Path) {
    let mut bytes = std::fs::read(from).unwrap();
    assert_eq!(&bytes[..4], b"II*\0", "{}", from.display());
    let ifd = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let entries = u16::from_le_bytes(bytes[ifd..ifd + 2].try_into().unwrap()) as usize;
    let mut removed = 0;
    for entry in 0..entries {
        let at = ifd + 2 + 12 * entry;
        let unused: u16 = match u16::from_le_bytes([bytes[at], bytes[at + 1]]) {
            33550 => 33551, // ModelPixelScale
            33922 => 33923, // ModelTiepoint
            34735 => 34738, // GeoKeyDirectory
            34736 => 34739, // GeoDoubleParams
            34737 => 34740, // GeoAsciiParams
            _ => continue,
        };
        bytes[at..at + 2].copy_from_slice(&unused.to_le_bytes());
        removed += 1;
    }
    assert!(removed >= 3, "{}", from.display());
    std::fs::write(to, bytes).unwrap();
    let copy = open_raster_lazy(to.to_str().unwrap()).unwrap();
    assert_eq!(copy.geotiff_has_geo_transform(), Some(false));
}

/// The `.aux.xml` GDAL writes beside a baseline TIFF: the CRS, and the
/// geotransform when no world file is asked for.
fn write_pam(tif: &Path, crs: &str, geo_transform: &str) {
    let crs = crs.replace('&', "&amp;").replace('"', "&quot;");
    std::fs::write(
        format!("{}.aux.xml", tif.display()),
        format!("<PAMDataset>\n  <SRS>{crs}</SRS>\n  {geo_transform}\n</PAMDataset>\n"),
    )
    .unwrap();
}

fn wkt(tif: &Path) -> String {
    let crs = open_raster_lazy(tif.to_str().unwrap()).unwrap().crs();
    crs.to_crs_info().wkt.expect("the fixture has a CRS")
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args)
        .env("RAYON_NUM_THREADS", "3")
        .current_dir(dir)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) {
    let result = run(dir, args);
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn refused(dir: &Path, args: &[&str], output: &str, message: &str) {
    let result = run(dir, args);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{args:?} succeeded");
    assert!(stderr.contains(message), "{args:?}: {stderr}");
    assert!(!dir.join(output).exists(), "{args:?} wrote {output}");
}

fn geo_transform(path: &Path) -> [f64; 6] {
    let raster = open_raster_lazy(path.to_str().unwrap()).unwrap();
    assert_eq!(raster.geotiff_has_geo_transform(), Some(true));
    raster.geo_transform()
}

/// The issue's 8 x 8 DEM, as `dem.tif` without georeferencing tags.
fn bare_dem(dir: &Path) -> String {
    write_raster(&dir.join("tagged.tif"), 8, 8, |x, y| {
        5.0 + 1.5 * (x + y) as f32
    });
    copy_without_geotags(&dir.join("tagged.tif"), &dir.join("dem.tif"));
    wkt(&dir.join("tagged.tif"))
}

#[test]
fn issue_14_outputs_keep_the_grid_and_crs() {
    let dir = directory("georef_issue_14");
    let crs = bare_dem(&dir);
    write_pam(&dir.join("dem.tif"), &crs, "");
    std::fs::write(dir.join("dem.tfw"), WORLD).unwrap();
    ok(&dir, &["pitremove", "-z", "dem.tif", "-fel", "fel.tif"]);
    ok(
        &dir,
        &[
            "dinfflowdir",
            "-fel",
            "dem.tif",
            "-ang",
            "ang.tif",
            "-slp",
            "slp.tif",
        ],
    );
    for name in ["fel.tif", "ang.tif", "slp.tif"] {
        assert_eq!(geo_transform(&dir.join(name)), TRANSFORM, "{name}");
        let raster = open_raster_lazy(dir.join(name).to_str().unwrap()).unwrap();
        assert_eq!(raster.geotiff_epsg(), Some(5070), "{name}");
    }
}

#[test]
fn sources_follow_gdals_order() {
    let dir = directory("georef_order");
    let crs = bare_dem(&dir);
    let other = "5.0\n0.0\n0.0\n-5.0\n2.5\n-2.5\n";
    let pam = "<GeoTransform>  5.0e+05,  1.0e+01,  0.0,  1.8e+06,  0.0, -1.0e+01</GeoTransform>";
    let check = |input: &str, case: &str| {
        ok(&dir, &["pitremove", "-z", input, "-fel", "fel.tif"]);
        assert_eq!(geo_transform(&dir.join("fel.tif")), TRANSFORM, "{case}");
    };
    let remove = |name: &str| std::fs::remove_file(dir.join(name)).unwrap();

    for world in ["dem.tfw", "dem.tifw", "dem.wld", "dem.TFW", "Dem.Tfw"] {
        std::fs::write(dir.join(world), WORLD).unwrap();
        check("dem.tif", world);
        remove(world);
    }
    std::fs::write(dir.join("dem.tfw"), WORLD).unwrap();
    std::fs::write(dir.join("dem.wld"), other).unwrap();
    check("dem.tif", "dem.tfw before dem.wld");
    std::fs::write(dir.join("dem.tfw"), "10.0\n0.0\n").unwrap();
    std::fs::write(dir.join("dem.wld"), WORLD).unwrap();
    check("dem.tif", "dem.wld after an invalid dem.tfw");
    remove("dem.wld");

    std::fs::write(dir.join("dem.tfw"), other).unwrap();
    write_pam(&dir.join("dem.tif"), &crs, pam);
    check("dem.tif", "dem.tif.aux.xml before dem.tfw");

    // A world file never overrides the tags, valid or not.
    for world in [other, "not a world file"] {
        std::fs::write(dir.join("tagged.tfw"), world).unwrap();
        check("tagged.tif", "tags before tagged.tfw");
    }
}

#[test]
fn unusable_sidecars_are_refused() {
    let dir = directory("georef_refused");
    let crs = bare_dem(&dir);
    let args = ["pitremove", "-z", "dem.tif", "-fel", "fel.tif"];

    std::fs::write(dir.join("dem.tfw"), "10.0\n0.0\n0.0\n").unwrap();
    refused(&dir, &args, "fel.tif", "dem.tfw does not hold a valid one");
    std::fs::remove_file(dir.join("dem.tfw")).unwrap();

    write_pam(
        &dir.join("dem.tif"),
        &crs,
        "<GeoTransform>1, 2</GeoTransform>",
    );
    refused(
        &dir,
        &args,
        "fel.tif",
        "dem.tif.aux.xml does not hold a valid one",
    );
    std::fs::remove_file(dir.join("dem.tif.aux.xml")).unwrap();

    // An incomplete .aux.xml is not loaded, as in GDAL: an error without
    // tags, the world file when there is one, the tags when they hold one.
    let truncated = "<PAMDataset><GeoTransform>0,1,0,0,0,-1";
    std::fs::write(dir.join("dem.tif.aux.xml"), truncated).unwrap();
    refused(
        &dir,
        &args,
        "fel.tif",
        "dem.tif.aux.xml is not a complete PAM XML document",
    );
    std::fs::write(dir.join("dem.tfw"), WORLD).unwrap();
    ok(&dir, &args);
    assert_eq!(geo_transform(&dir.join("fel.tif")), TRANSFORM);
    std::fs::remove_file(dir.join("dem.tfw")).unwrap();
    std::fs::remove_file(dir.join("dem.tif.aux.xml")).unwrap();
    std::fs::remove_file(dir.join("fel.tif")).unwrap();
    std::fs::write(dir.join("tagged.tif.aux.xml"), truncated).unwrap();
    ok(&dir, &["pitremove", "-z", "tagged.tif", "-fel", "fel.tif"]);
    assert_eq!(geo_transform(&dir.join("fel.tif")), TRANSFORM);
    std::fs::remove_file(dir.join("tagged.tif.aux.xml")).unwrap();
    std::fs::remove_file(dir.join("fel.tif")).unwrap();

    std::fs::write(
        dir.join("dem.tab"),
        "Definition Table\n  File \"dem.tif\"\n  Type \"RASTER\"\n  \
         (500000,1800000) (0,0) Label \"Pt 1\",\n",
    )
    .unwrap();
    refused(&dir, &args, "fel.tif", "dem.tab, which is not supported");
    // A vector table of the same name says nothing about the DEM.
    std::fs::write(dir.join("dem.tab"), "Definition Table\n  Type NATIVE\n").unwrap();
    ok(&dir, &args);
}

/// The commands under test: inputs are read from `in/`, outputs go to `out/`.
/// Together they open every raster input of every tool.
const COMMANDS: &[&str] = &[
    "pitremove -z in/dem.tif -fel out/fel.tif -depmask in/mask.tif",
    "d8flowdir -fel in/fel.tif -p out/p.tif -sd8 out/sd8.tif",
    "aread8 -p in/p.tif -ad8 out/ad8.tif",
    "dinfflowdir -fel in/fel.tif -ang out/ang.tif -slp out/slp.tif",
    "areadinf -ang in/ang.tif -sca out/sca.tif -wg in/mask.tif",
    "threshold -ssa in/ad8.tif -src out/src.tif -thresh 20 -mask in/mask.tif",
    "dinfdistdown -ang in/ang.tif -src in/src.tif -fel in/fel.tif -wg in/mask.tif \
     -dd out/dd_h.tif -m ave h",
    "dinfdistdown -ang in/ang.tif -src in/src.tif -fel in/fel.tif -dd out/dd_v.tif -m min v",
    "dinfdistdown -ang in/ang.tif -src in/src.tif -fel in/fel.tif -dd out/dd_s.tif -m max s",
    "streamnet -fel in/fel.tif -p in/p.tif -ad8 in/ad8.tif -src in/src.tif -ord out/ord.tif \
     -tree out/tree.dat -coord out/coord.dat -net out/net.shp -w out/w.tif",
    "polygonize -w in/w.tif -fel in/fel.tif -checked in/ad8.tif -net in/net.shp -o out/polygons",
    "edge-qa -fel in/fel.tif -checked in/ad8.tif -qa out/edge_qa.json",
    "pipeline -z in/dem.tif -depmask in/mask.tif -fel out/pipe_fel.tif -p out/pipe_p.tif \
     -sd8 out/pipe_sd8.tif -ad8 out/pipe_ad8.tif -src out/pipe_src.tif -thresh 20 \
     --cog-dir out/cogs",
    "pipeline --dinf -z in/dem.tif -ang out/pipe_ang.tif -slp out/pipe_slp.tif \
     -sca out/pipe_sca.tif",
    "delineate -z in/dem.tif --out out/delineate --thresh 20 --write-native-rasters out/native",
    // Out of core.
    "pitremove -z in/dem.tif -fel out/t_fel.tif -depmask in/mask.tif --mode tiled --tile-size 17",
    "d8flowdir -fel in/fel.tif -p out/t_p.tif -sd8 out/t_sd8.tif --mode tiled --tile-size 17",
    "aread8 -p in/p.tif -ad8 out/t_ad8.tif --mode tiled --tile-size 17",
    "dinfflowdir -fel in/fel.tif -ang out/t_ang.tif -slp out/t_slp.tif --mode tiled --tile-size 17",
    "areadinf -ang in/ang.tif -sca out/t_sca.tif -wg in/mask.tif --mode tiled --tile-size 17",
    "threshold -ssa in/ad8.tif -src out/t_src.tif -thresh 20 -mask in/mask.tif --mode tiled \
     --tile-size 17",
    "pipeline -z in/dem.tif -depmask in/mask.tif -fel out/t_pipe_fel.tif -p out/t_pipe_p.tif \
     -sd8 out/t_pipe_sd8.tif -ad8 out/t_pipe_ad8.tif --cog-dir out/t_cogs --mode tiled \
     --tile-size 17",
    "delineate -z in/dem.tif --out out/t_delineate --thresh 20 --mode tiled --tile-size 32",
];

fn files(dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            for (below, path) in files(&path) {
                found.insert(format!("{name}/{below}"), path);
            }
        } else {
            found.insert(name, path);
        }
    }
    found
}

#[test]
fn every_tool_gives_the_bytes_of_internally_georeferenced_inputs() {
    let root = directory("georef_every_tool");
    let (tagged, world, pam) = (root.join("tagged"), root.join("world"), root.join("pam"));
    for dir in [&tagged, &world, &pam] {
        for sub in ["in", "out"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
    }
    let (width, height) = (70, 53);
    write_raster(&tagged.join("in/dem.tif"), width, height, |x, y| {
        let hash = ((x * 0x9E37 + 7) ^ (y * 0x85EB + 3)).wrapping_mul(0xC2B2) >> 4 & 0xFF;
        100.0 - 0.3 * x as f32 - 0.2 * y as f32 + hash as f32 / 200.0
    });
    write_raster(&tagged.join("in/mask.tif"), width, height, |x, y| {
        f32::from(u8::from(x == 20 && y == 20))
    });
    for command in COMMANDS {
        ok(&tagged, &command.split_whitespace().collect::<Vec<_>>());
        // Outputs are the inputs of later commands.
        for (name, path) in files(&tagged.join("out")) {
            if !name.contains('/') {
                std::fs::copy(path, tagged.join("in").join(name)).unwrap();
            }
        }
    }
    let crs = wkt(&tagged.join("in/dem.tif"));
    for (name, path) in files(&tagged.join("in")) {
        for dir in [&world, &pam] {
            let to = dir.join("in").join(&name);
            if !name.ends_with(".tif") {
                std::fs::copy(&path, &to).unwrap();
                continue;
            }
            copy_without_geotags(&path, &to);
            if dir == &world {
                std::fs::write(to.with_extension("tfw"), WORLD).unwrap();
                write_pam(&to, &crs, "");
            } else {
                let values = TRANSFORM.map(|value| format!("{value:e}")).join(", ");
                write_pam(&to, &crs, &format!("<GeoTransform>{values}</GeoTransform>"));
            }
        }
    }
    let expected = files(&tagged.join("out"));
    for dir in [&world, &pam] {
        for command in COMMANDS {
            ok(dir, &command.split_whitespace().collect::<Vec<_>>());
        }
        let written = files(&dir.join("out"));
        assert!(written.keys().eq(expected.keys()));
        for (name, path) in &expected {
            if name.ends_with(".tif") {
                assert_eq!(geo_transform(&written[name]), TRANSFORM, "{name}");
            }
            assert!(
                std::fs::read(path).unwrap() == std::fs::read(&written[name]).unwrap(),
                "{} differs from the output for georeferencing tags",
                written[name].display()
            );
        }
    }
}

/// A sidecar that cannot be read does not stop a GeoTIFF with tags from
/// opening. Windows lets a test lock a file against reading.
#[cfg(windows)]
#[test]
fn unreadable_pam_leaves_the_tags_in_use() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = directory("georef_unreadable");
    let crs = bare_dem(&dir);
    write_pam(&dir.join("tagged.tif"), &crs, "");
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(dir.join("tagged.tif.aux.xml"))
        .unwrap();
    ok(&dir, &["pitremove", "-z", "tagged.tif", "-fel", "fel.tif"]);
    assert_eq!(geo_transform(&dir.join("fel.tif")), TRANSFORM);
}

/// An unreadable `.tab` sidecar beside a tagless GeoTIFF must fail closed when
/// no usable world file exists, while still allowing a valid `.tfw` fallback.
#[cfg(windows)]
#[test]
fn unreadable_tab_fails_without_fallback_and_uses_world_file_when_present() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = directory("georef_unreadable_tab");
    bare_dem(&dir);
    let tab = dir.join("dem.tab");
    std::fs::write(&tab, "!table\n(500000,1800000) (0,0) Label \"Pt 1\",\n").unwrap();
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&tab)
        .unwrap();

    // Without a world file, opening the tagless GeoTIFF fails instead of silently
    // falling back to a unit-pixel grid.
    refused(
        &dir,
        &["pitremove", "-z", "dem.tif", "-fel", "fel_err.tif"],
        "fel_err.tif",
        "dem.tab",
    );

    // With a valid .tfw world file present, the fallback still succeeds.
    std::fs::write(dir.join("dem.tfw"), WORLD).unwrap();
    ok(&dir, &["pitremove", "-z", "dem.tif", "-fel", "fel_ok.tif"]);
    assert_eq!(geo_transform(&dir.join("fel_ok.tif")), TRANSFORM);
}
