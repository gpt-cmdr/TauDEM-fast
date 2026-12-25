// SPDX-License-Identifier: GPL-3.0-only
//! `pipeline --cog-dir`: the four COG products are the same bytes in memory
//! and tiled (several tile sizes, checked and `-nc`), and their pixels are
//! `fim-commander`'s conversions of the plain GeoTIFF outputs.

use std::path::{Path, PathBuf};
use std::process::Command;

use taudem_fast::cog::{COG_NODATA, CogProduct, SQFT_PER_SQMI};
use terrio::{
    DataType, GeoTiffWriter, Raster, RasterConfig, RasterDataset, RasterWriteOptions, TiffSample,
    Window, open_raster_lazy,
};

// Wider and taller than one 512-cell COG tile, so the files have overviews
// and the writers more than one slab.
const WIDTH: usize = 700;
const HEIGHT: usize = 613;
const DEM_NODATA: f32 = -9999.0;
const CELL_AREA_SQFT: f64 = 107.639_104_167_097_2;

fn directory(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A tilted surface with noise, pits, flat plateaus, a nodata frame on two
/// sides and a nodata hole: every branch of every product.
fn dem() -> Vec<f32> {
    let mut z = vec![0.0f32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let hash =
                ((x as u64 * 0x9E37_79B9) ^ (y as u64 * 0x85EB_CA6B)).wrapping_mul(0xC2B2_AE35);
            let noise = (hash >> 40) as f32 / (1u64 << 24) as f32;
            let mut v = 0.02 * x as f32 + 0.015 * y as f32 + 0.6 * noise;
            if (100..260).contains(&x) && (80..300).contains(&y) {
                v = 9.0; // a plateau crossing tile seams
            }
            if (400..520).contains(&x) && (350..520).contains(&y) {
                v = (v * 0.25).round(); // terraces: flats and pits
            }
            if x < 3 || y + 4 >= HEIGHT || ((300..330).contains(&x) && (200..240).contains(&y)) {
                v = DEM_NODATA;
            }
            z[y * WIDTH + x] = v;
        }
    }
    z
}

fn write_dem(dir: &Path) {
    let raster = Raster::new(RasterConfig {
        cols: WIDTH,
        rows: HEIGHT,
        bands: 1,
        x_min: 500_000.0,
        y_min: 4_000_000.0,
        cell_size: 10.0,
        nodata: f64::from(DEM_NODATA),
        data_type: DataType::F32,
        ..Default::default()
    });
    let mut writer = GeoTiffWriter::create(
        dir.join("dem.tif").to_str().unwrap(),
        &RasterDataset::new(raster, true),
        &RasterWriteOptions::default(),
    )
    .unwrap();
    writer.write_rows_slice(&dem(), HEIGHT, None).unwrap();
    writer.finish().unwrap();
}

fn run(dir: &Path, args: &[&str]) {
    let result = Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args(args)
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

fn read<T: TiffSample + Default>(path: &Path, nodata: f64) -> Vec<T> {
    let raster = open_raster_lazy(path.to_str().unwrap()).unwrap();
    assert_eq!(raster.band_nodata(1), Some(nodata), "{}", path.display());
    assert_eq!((raster.width(), raster.height()), (WIDTH, HEIGHT));
    let mut data = vec![T::default(); WIDTH * HEIGHT];
    raster
        .read_geotiff_samples_into(Window::new(0, 0, WIDTH, HEIGHT), 1, None, &mut data)
        .unwrap();
    data
}

fn bits(values: &[f32]) -> Vec<u32> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// Checks `cogs` against the plain outputs: `area` is the primary area
/// and `checked` the checked one.
fn check_values(dir: &Path, cogs: &str, area: &str, checked: &str) {
    let fel = read::<f32>(&dir.join("fel.tif"), f64::from(taudem_fast::FEL_NODATA));
    let p = read::<i16>(&dir.join("p.tif"), f64::from(i16::MIN));
    let area = read::<f32>(&dir.join(area), -1.0);
    let checked = read::<f32>(&dir.join(checked), -1.0);
    let cog = |product: CogProduct| {
        read::<f32>(
            &dir.join(cogs).join(product.file_name()),
            f64::from(COG_NODATA),
        )
    };
    let factor = CELL_AREA_SQFT / SQFT_PER_SQMI;
    let valid = |i: usize| fel[i] != taudem_fast::FEL_NODATA;
    let filled: Vec<f32> = (0..fel.len())
        .map(|i| if valid(i) { fel[i] } else { COG_NODATA })
        .collect();
    let direction: Vec<f32> = p
        .iter()
        .map(|&c| {
            if c == i16::MIN {
                COG_NODATA
            } else {
                f32::from(c)
            }
        })
        .collect();
    let sqmi: Vec<f32> = area
        .iter()
        .map(|&a| {
            if a == -1.0 {
                COG_NODATA
            } else {
                (f64::from(a) * factor) as f32
            }
        })
        .collect();
    let edge: Vec<f32> = (0..fel.len())
        .map(|i| match (valid(i), checked[i] == -1.0) {
            (false, _) => COG_NODATA,
            (true, true) => 1.0,
            (true, false) => 0.0,
        })
        .collect();
    assert_eq!(bits(&cog(CogProduct::FilledDem)), bits(&filled));
    assert_eq!(bits(&cog(CogProduct::FlowDirection)), bits(&direction));
    assert_eq!(bits(&cog(CogProduct::FlowAccumulationSqmi)), bits(&sqmi));
    assert_eq!(bits(&cog(CogProduct::EdgeContamination)), bits(&edge));
    // The surface has contaminated and clean valid cells.
    let e = cog(CogProduct::EdgeContamination);
    assert!(e.contains(&1.0) && e.contains(&0.0) && e.contains(&COG_NODATA));
}

fn same_files(dir: &Path, a: &str, b: &str) {
    for product in CogProduct::ALL {
        let x = std::fs::read(dir.join(a).join(product.file_name())).unwrap();
        let y = std::fs::read(dir.join(b).join(product.file_name())).unwrap();
        assert!(x == y, "{a} and {b} differ in {}", product.file_name());
    }
}

#[test]
fn cog_products_match_the_plain_outputs_in_every_mode() {
    let dir = directory("cog-cli");
    write_dem(&dir);
    let area = format!("{CELL_AREA_SQFT}");
    let common = ["pipeline", "-z", "dem.tif", "--cell-area-sqft", &area];
    // Checked area (the default), in memory with the plain outputs.
    run(
        &dir,
        &[
            &common[..],
            &[
                "-fel",
                "fel.tif",
                "-p",
                "p.tif",
                "-ad8",
                "ad8.tif",
                "--ad8-nc",
                "ad8_nc.tif",
                "--cog-dir",
                "mem",
                "--mode",
                "in-memory",
            ],
        ]
        .concat(),
    );
    check_values(&dir, "mem", "ad8.tif", "ad8.tif");
    // Tiled: aligned and unaligned tiles, rows of tiles shorter and taller
    // than the COG's 512-row slabs.
    for (tiles, out) in [("128", "t128"), ("96", "t96"), ("640", "t640")] {
        run(
            &dir,
            &[
                &common[..],
                &[
                    "--cog-dir",
                    out,
                    "--mode",
                    "tiled",
                    "--tile-size",
                    tiles,
                    "--max-memory",
                    "256M",
                ],
            ]
            .concat(),
        );
        same_files(&dir, "mem", out);
    }
    // -nc: the unchecked area in square miles, edge contamination still from
    // the checked area.
    run(
        &dir,
        &[
            &common[..],
            &["-nc", "--cog-dir", "nc_mem", "--mode", "in-memory"],
        ]
        .concat(),
    );
    check_values(&dir, "nc_mem", "ad8_nc.tif", "ad8.tif");
    run(
        &dir,
        &[
            &common[..],
            &[
                "-nc",
                "--cog-dir",
                "nc_tiled",
                "--mode",
                "tiled",
                "--tile-size",
                "128",
                "--max-memory",
                "256M",
            ],
        ]
        .concat(),
    );
    same_files(&dir, "nc_mem", "nc_tiled");
}

#[test]
fn cog_dir_needs_a_cell_area_without_a_projected_crs() {
    let dir = directory("cog-cli-units");
    write_dem(&dir);
    let result = Command::new(env!("CARGO_BIN_EXE_taudem-fast"))
        .args([
            "pipeline",
            "-z",
            "dem.tif",
            "--cog-dir",
            "out",
            "--mode",
            "in-memory",
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let message = String::from_utf8_lossy(&result.stderr);
    assert!(message.contains("--cell-area-sqft"), "{message}");
    assert!(!dir.join("out").exists(), "refused before any output");
}
