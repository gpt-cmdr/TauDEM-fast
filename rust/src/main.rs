// SPDX-License-Identifier: GPL-3.0-only

mod d8flowdir_tiled;
mod delineate;
mod delineate_tiled;
mod distdown_cmd;
mod georef;
mod io;
mod polygonize_cmd;
mod sha256;
mod streamnet_cli;
mod threshold_tiled;
mod tiled_aread8;
mod tiled_dinf;
mod tiled_pipeline;

use std::{
    collections::HashMap,
    env,
    process::ExitCode,
    time::{Duration, Instant},
};

use io::{CogRequest, Product, Raster, Result, write};
use rayon::prelude::*;
use taudem_fast::area_tiled::{AreaOptions, Arithmetic};
use taudem_fast::cog::{self, CogFile, CogProduct};
use taudem_fast::pitremove_tiled::PitRemovePlan;
use taudem_fast::profile::{self, CountingAlloc};
use taudem_fast::threshold::{STREAM_NODATA, threshold};
use taudem_fast::tiling::{ExecutionMode, ExecutionOptions, TileSpec, auto_tile_size};
use taudem_fast::{
    ANGLE_NODATA, FEL_NODATA, Grid, SCALAR_NODATA, Surface, d8_steep, dinf_flow, pit_remove,
    try_area_d8, try_area_d8_dual, try_area_dinf, try_area_dinf_dual, try_area_dinf_geodesic,
};
use terrio::open_raster_lazy;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

const HELP: &str = "\
taudem-fast pitremove  -z DEM -fel FILLED [-4] [-depmask MASK]
taudem-fast d8flowdir  -fel FILLED -p DIRECTIONS -sd8 SLOPE
taudem-fast aread8     -p DIRECTIONS -ad8 AREA [-nc | --ad8-nc UNCHECKED] [--exact-area]
taudem-fast dinfflowdir -fel FILLED -ang ANGLES -slp SLOPE
taudem-fast areadinf   -ang ANGLES -sca AREA [-wg WEIGHTS] [-nc | --sca-nc UNCHECKED]
                         [--geodesic-area]
taudem-fast threshold  -ssa AREA -src STREAMS [-thresh VALUE] [-mask MASK]
taudem-fast streamnet  -fel FILLED -p DIRECTIONS -ad8 AREA -src STREAMS
                         -ord ORDER -tree TREE -coord COORD -net NETWORK.shp -w LABELS
                         [--emulate-ranks N] [-sw] [--geodesic-area] (in-memory only)
taudem-fast pipeline   -z DEM [-fel FILLED] [-p DIRECTIONS] [-sd8 SLOPE] [-ad8 AREA]
                         [-4] [-depmask MASK] [-nc | --ad8-nc UNCHECKED]
                         [-src STREAMS [-thresh VALUE]]
                         [--cog-dir DIR [--cell-area-sqft SQFT]]
taudem-fast pipeline   --dinf -z DEM [-fel FILLED] [-ang ANGLES] [-slp SLOPE]
                         [-sca AREA] [-4] [-depmask MASK] [-nc | --sca-nc UNCHECKED]
                         [--geodesic-area] (in-memory only)
Every subcommand above also accepts --profile-json PATH, --mode auto|in-memory|tiled,
--max-memory BYTES (such as 4G), --tile-size CELLS and --scratch-dir DIR,
and so does dinfdistdown (below).

Raster inputs and outputs are GeoTIFFs. Pipeline computes area even without
output paths. -nc disables edge-contamination checks. --ad8-nc writes
unchecked area alongside the default checked -ad8 using one accumulation.
dinfflowdir, areadinf and dinfdistdown also run tiled; pipeline --dinf runs in
memory.
--sca-nc writes unchecked specific catchment area. Supply -sca as well
to write the checked area from the same accumulation.
Pipeline thresholds its primary area (checked unless -nc). Cutoff defaults
to 100. Pipeline --cog-dir also writes fim-commander's Float32 COGs there
(nodata -9999): filled_dem.tif, flow_direction.tif,
flow_accumulation_sqmi.tif (the primary area in square miles) and
edge_contamination.tif (1 where the checked area is nodata on the DEM).
The cell area comes from the geotransform and the CRS's linear unit. That needs
a projected CRS whose planar areas are within 2% of the area on the ground at
nine points of the DEM; Web Mercator passes only near the equator.
--cell-area-sqft gives the cell area instead and is used as given.
Threshold -mask includes cells where the raw mask sample is >= 0.
--profile-json writes phase timings, counters and memory use as JSON.
--mode tiled runs out of core within --max-memory; auto (the default) runs
tiled when the in-memory estimate exceeds the budget or the raster exceeds
the in-memory cell limit, and in memory otherwise. The tiled pipeline is
fused: the DEM is read once and every stage shares one tile cache.
--max-memory defaults to the smaller of 65% of usable and 75% of available
memory. Tiled outputs match the in-memory ones bit for bit; --exact-area
(tiled aread8 only) instead sums exact integer counts, which differ from
TauDEM's float sums above 2^24 cells.
On a geographic CRS, areadinf, pipeline --dinf and streamnet compute area from
one cell width or the middle row's cell, as C++ TauDEM does, and warn on stderr.
--geodesic-area uses each cell's true WGS84 area instead (not a TauDEM result).
On a projected CRS areas are planar and the option changes nothing. Where planar
area is more than 2% off the area on the ground, these commands warn, and refuse
the option. It cannot be used with areadinf -wg.
Set RAYON_NUM_THREADS to control the number of worker threads.

Catchment polygons, stream and outlet GeoParquet, and coverage QA:
";

fn main() -> ExitCode {
    match run(env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("taudem-fast: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Vec<String>) -> Result<()> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err(HELP.into());
    };
    if matches!(command, "--help" | "-h" | "help")
        || args
            .get(1)
            .is_some_and(|s| matches!(s.as_str(), "-h" | "--help"))
    {
        println!(
            "{HELP}{}

{}",
            polygonize_cmd::HELP,
            delineate::HELP
        );
        println!("\n{}", distdown_cmd::HELP);
        return Ok(());
    }
    if matches!(command, "--version" | "-V") {
        println!("taudem-fast {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    match command {
        "polygonize" => return polygonize_cmd::run_polygonize(&args[1..]),
        "edge-qa" => return polygonize_cmd::run_edge_qa(&args[1..]),
        "delineate" => return delineate::run(&args[1..]),
        "dinfdistdown" => return distdown_cmd::run(&args[1..]),
        _ => {}
    }
    let (required, optional): (&[&str], &[&str]) = match command {
        "pitremove" => (&["-z", "-fel"], &["-4", "-depmask"]),
        "d8flowdir" => (&["-fel", "-p", "-sd8"], &[]),
        "aread8" => (&["-p", "-ad8"], &["-nc", "--ad8-nc", "--exact-area"]),
        "dinfflowdir" => (&["-fel", "-ang", "-slp"], &[]),
        "areadinf" => (
            &["-ang", "-sca"],
            &["-nc", "--sca-nc", "-wg", "--geodesic-area"],
        ),
        "threshold" => (&["-ssa", "-src"], &["-thresh", "-mask"]),
        "streamnet" => (
            &[
                "-fel", "-p", "-ad8", "-src", "-ord", "-tree", "-coord", "-net", "-w",
            ],
            &["--emulate-ranks", "-sw", "--geodesic-area"],
        ),
        "pipeline" => (
            &["-z"],
            &[
                "-fel",
                "-p",
                "-sd8",
                "-ad8",
                "-4",
                "-depmask",
                "-nc",
                "--ad8-nc",
                "-src",
                "-thresh",
                "--cog-dir",
                "--cell-area-sqft",
                "--dinf",
                "-ang",
                "-slp",
                "-sca",
                "--sca-nc",
                "--geodesic-area",
            ],
        ),
        _ => return Err(format!("unknown subcommand {command}\n{HELP}").into()),
    };
    let mut options = HashMap::new();
    let argv = args.clone();
    let mut args = args[1..].iter();
    while let Some(flag) = args.next().map(String::as_str) {
        let flag = if flag == "-4way" { "-4" } else { flag };
        if !required.contains(&flag)
            && !optional.contains(&flag)
            && flag != "--profile-json"
            && !ExecutionOptions::FLAGS.contains(&flag)
        {
            return Err(if command == "streamnet"
                && matches!(flag, "-o" | "-olyr" | "-olyrno" | "-netlyr")
            {
                format!("{flag} is unsupported by taudem-fast streamnet")
            } else if command == "areadinf" && matches!(flag, "-o" | "-lyrname" | "-lyrno") {
                "areadinf does not support outlet-restricted accumulation (-o)".to_string()
            } else if matches!(flag, "-o" | "-wg" | "-sfdr") {
                format!("{flag} is not supported in stage one")
            } else {
                format!("unknown option {flag} for {command}")
            }
            .into());
        }
        let value = if matches!(
            flag,
            "-4" | "-nc" | "--exact-area" | "-sw" | "--dinf" | "--geodesic-area"
        ) {
            ""
        } else {
            args.next()
                .filter(|path| flag == "-thresh" || !path.starts_with('-'))
                .ok_or_else(|| {
                    let what = if matches!(
                        flag,
                        "--mode"
                            | "--max-memory"
                            | "--tile-size"
                            | "-thresh"
                            | "--emulate-ranks"
                            | "--cell-area-sqft"
                    ) {
                        "value"
                    } else {
                        "path"
                    };
                    format!("{flag} requires a {what}")
                })?
        };
        if options.insert(flag, value).is_some() {
            return Err(format!("duplicate option {flag}").into());
        }
    }
    for flag in required {
        if !options.contains_key(flag) {
            return Err(format!("{command} requires {flag}\n{HELP}").into());
        }
    }
    let nc_path = options.get("--ad8-nc").copied();
    if nc_path.is_some() && options.contains_key("-nc") {
        return Err(
            "--ad8-nc writes an unchecked output alongside the checked product; omit -nc".into(),
        );
    }
    if nc_path.is_some() && nc_path == options.get("-ad8").copied() {
        return Err("-ad8 and --ad8-nc require distinct output paths".into());
    }
    let dinf_pipeline = options.contains_key("--dinf");
    let sca_nc = options.get("--sca-nc").copied();
    if sca_nc.is_some() && options.contains_key("-nc") {
        return Err(
            "--sca-nc writes an unchecked output alongside the checked product; omit -nc".into(),
        );
    }
    if sca_nc.is_some() && sca_nc == options.get("-sca").copied() {
        return Err("-sca and --sca-nc require distinct output paths".into());
    }
    let geodesic = options.contains_key("--geodesic-area");
    if geodesic && options.contains_key("-wg") {
        return Err("--geodesic-area cannot be used with -wg, which replaces the cell area".into());
    }
    if command == "pipeline" {
        let dinf_outputs = ["-ang", "-slp", "-sca", "--sca-nc"];
        let d8_only = [
            "-p",
            "-sd8",
            "-ad8",
            "--ad8-nc",
            "-src",
            "-thresh",
            "--cog-dir",
            "--cell-area-sqft",
        ];
        if dinf_pipeline
            && let Some(flag) = d8_only.iter().find(|flag| options.contains_key(**flag))
        {
            return Err(format!("{flag} requires the D8 pipeline").into());
        }
        if !dinf_pipeline && dinf_outputs.iter().any(|flag| options.contains_key(flag)) {
            return Err("pipeline D-infinity outputs require --dinf".into());
        }
        if !dinf_pipeline && geodesic {
            return Err("pipeline --geodesic-area requires --dinf; D8 area is a cell count".into());
        }
    }
    if command == "pipeline" && options.contains_key("-thresh") && !options.contains_key("-src") {
        return Err("pipeline -thresh requires -src".into());
    }
    if options.contains_key("--cell-area-sqft") && !options.contains_key("--cog-dir") {
        return Err("--cell-area-sqft requires --cog-dir".into());
    }
    let cog_request = options
        .get("--cog-dir")
        .map(|dir| -> Result<CogRequest> {
            let given = options
                .get("--cell-area-sqft")
                .map(|value| {
                    value
                        .parse::<f64>()
                        .ok()
                        .filter(|area| area.is_finite() && *area > 0.0)
                        .ok_or_else(|| format!("invalid --cell-area-sqft value {value:?}"))
                })
                .transpose()?;
            let cell_area_sqft = Raster::open(options["-z"])?.cell_area_sqft(given)?;
            std::fs::create_dir_all(dir).map_err(|error| format!("creating {dir}: {error}"))?;
            Ok(CogRequest {
                dir: dir.into(),
                sqmi_per_cell: cog::sqmi_per_cell(cell_area_sqft),
            })
        })
        .transpose()?;
    // Thresholdmn.cpp reads the cutoff with sscanf("%f"), and Threshold.cpp
    // compares that float directly with each float32 SSA sample.
    let cutoff = options
        .get("-thresh")
        .map(|value| {
            value
                .parse::<f32>()
                .map_err(|_| format!("invalid -thresh value {value:?}"))
        })
        .transpose()?
        .unwrap_or(100.0);
    let execution = ExecutionOptions::from_flags(|flag| options.get(flag).copied())?;
    let exact_area = options.contains_key("--exact-area");
    let tiled = wants_tiled(command, &options, &execution)?;

    profile::start();
    let total = Instant::now();
    let mut timings = Timings::default();
    let cells;
    let check_contamination = !options.contains_key("-nc");
    let output = |timing: &mut Timings, raster: &Raster, flag: &str, product: Product<'_>| {
        if let Some(path) = options.get(flag) {
            let _span = profile::span(format!("write.{}", flag.trim_start_matches('-')));
            let start = Instant::now();
            write(path, &raster.header, product)
                .map_err(|error| format!("writing {path}: {error}"))?;
            timing.write += start.elapsed();
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    };

    // An in-memory COG product, filled from whole grids in 512-row slabs.
    let write_cog = |timing: &mut Timings,
                     raster: &Raster,
                     product: CogProduct,
                     fill: &dyn Fn(std::ops::Range<usize>, &mut [f32])|
     -> Result<()> {
        let Some(request) = &cog_request else {
            return Ok(());
        };
        let _span = profile::span(format!("write.cog.{}", product.name()));
        let start = Instant::now();
        let path = request.dir.join(product.file_name());
        let header = cog::cog_header(&raster.header);
        let width = header.raster.cols;
        CogFile::create(&path, &header)
            .and_then(|mut file| {
                file.write_with(|row, slab| fill(row * width..row * width + slab.len(), slab))?;
                file.finish()
            })
            .map_err(|error| format!("writing {}: {error}", path.display()))?;
        timing.write += start.elapsed();
        Ok(())
    };
    // The areas' COG products: the primary area in square miles, and edge
    // contamination from the DEM's valid cells (`valid`, one bit per cell)
    // and the checked area (nodata where `checked_nodata`).
    let write_area_cogs = |timings: &mut Timings,
                           raster: &Raster,
                           primary: &[f32],
                           valid: &[u64],
                           checked_nodata: &(dyn Fn(usize) -> bool + Sync)|
     -> Result<()> {
        let factor = cog_request.as_ref().expect("--cog-dir").sqmi_per_cell;
        write_cog(
            timings,
            raster,
            CogProduct::FlowAccumulationSqmi,
            &|cells, slab| {
                for (out, &area) in slab.iter_mut().zip(&primary[cells]) {
                    *out = cog::accumulation_value(area, factor);
                }
            },
        )?;
        write_cog(
            timings,
            raster,
            CogProduct::EdgeContamination,
            &|cells, slab| {
                for (out, cell) in slab.iter_mut().zip(cells) {
                    let is_valid = valid[cell / 64] >> (cell % 64) & 1 == 1;
                    *out = cog::edge_value(
                        is_valid,
                        if checked_nodata(cell) {
                            SCALAR_NODATA
                        } else {
                            0.0
                        },
                    );
                }
            },
        )
    };

    let write_area = |timings: &mut Timings,
                      raster: &Raster,
                      grid: Grid,
                      direction: &[u8],
                      valid: Option<&[u64]>| {
        let start = Instant::now();
        let span = profile::span("aread8");
        let wants_primary =
            options.contains_key("-ad8") || options.contains_key("-src") || cog_request.is_some();
        // With -nc the primary area is unchecked, but edge contamination
        // still needs the checked one: accumulate once for both.
        let unchecked_primary_cogs = cog_request.is_some() && !check_contamination;
        let area = if unchecked_primary_cogs {
            let both = try_area_d8_dual(grid, direction)?;
            drop(span);
            timings.stage("AreaD8", start);
            let valid = valid.expect("valid cells kept for COGs");
            let unchecked = &both.unchecked;
            write_area_cogs(timings, raster, unchecked, valid, &|cell| {
                unchecked[cell] == SCALAR_NODATA || both.contaminated(cell)
            })?;
            both.unchecked
        } else if nc_path.is_some() && wants_primary {
            let both = try_area_d8_dual(grid, direction)?;
            drop(span);
            timings.stage("AreaD8", start);
            output(
                timings,
                raster,
                "--ad8-nc",
                Product::Float(&both.unchecked, SCALAR_NODATA),
            )?;
            let start = Instant::now();
            let span = profile::span("area.mask_checked");
            let checked = both.into_checked();
            drop(span);
            timings.add("AreaD8 masking", start.elapsed());
            checked
        } else {
            let area = try_area_d8(grid, direction, check_contamination && nc_path.is_none())?;
            drop(span);
            timings.stage("AreaD8", start);
            output(
                timings,
                raster,
                "--ad8-nc",
                Product::Float(&area, SCALAR_NODATA),
            )?;
            area
        };
        if cog_request.is_some() && !unchecked_primary_cogs {
            let valid = valid.expect("valid cells kept for COGs");
            write_area_cogs(timings, raster, &area, valid, &|cell| {
                area[cell] == SCALAR_NODATA
            })?;
        }
        output(
            timings,
            raster,
            "-ad8",
            Product::Float(&area, SCALAR_NODATA),
        )?;
        output(
            timings,
            raster,
            "-src",
            Product::ShortRows(
                &|row, out| {
                    let start = row * grid.width();
                    threshold(
                        &area[start..start + out.len()],
                        SCALAR_NODATA,
                        cutoff,
                        None,
                        out,
                    );
                },
                STREAM_NODATA,
            ),
        )?;
        // A compute-only pipeline still consumes its final product.
        std::hint::black_box(area);
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    // The true cell sizes for a D-infinity area. This warns about the grid or
    // refuses it, so it runs once, before the first output. Weights replace the
    // cell size; a pipeline need not write the area.
    let sca_cells = |raster: &Raster| {
        let writes = options.contains_key("-sca") || sca_nc.is_some();
        if writes && !options.contains_key("-wg") {
            raster.area_cells(geodesic, io::sca_warning)
        } else {
            Ok(None)
        }
    };
    let write_sca = |timings: &mut Timings,
                     raster: &Raster,
                     grid: Grid,
                     angles: &[f32],
                     nodata: f32,
                     spacing: &[(f64, f64)],
                     cells: Option<&[(f64, f64)]>,
                     weights: Option<&[f32]>| {
        let dual = || match cells {
            Some(cells) => try_area_dinf_geodesic(grid, angles, nodata, spacing, cells),
            None => try_area_dinf_dual(grid, angles, nodata, spacing, weights),
        };
        let start = Instant::now();
        let span = profile::span("areadinf");
        let area = if sca_nc.is_some() && options.contains_key("-sca") {
            let both = dual()?;
            drop(span);
            timings.stage("AreaDinf", start);
            output(
                timings,
                raster,
                "--sca-nc",
                Product::Float(&both.unchecked, SCALAR_NODATA),
            )?;
            let start = Instant::now();
            let area = both.into_checked();
            timings.add("AreaDinf masking", start.elapsed());
            area
        } else {
            let check = check_contamination && sca_nc.is_none();
            let area = if cells.is_none() {
                try_area_dinf(grid, angles, nodata, spacing, weights, check)?
            } else if check {
                dual()?.into_checked()
            } else {
                dual()?.unchecked
            };
            drop(span);
            timings.stage("AreaDinf", start);
            output(
                timings,
                raster,
                "--sca-nc",
                Product::Float(&area, SCALAR_NODATA),
            )?;
            area
        };
        output(
            timings,
            raster,
            "-sca",
            Product::Float(&area, SCALAR_NODATA),
        )?;
        std::hint::black_box(area);
        Ok::<(), Box<dyn std::error::Error>>(())
    };
    if command == "streamnet" {
        cells = streamnet_cli::run(&options, &mut timings)?;
    } else if command == "threshold" {
        let reading = profile::span("read");
        let mut raster = Raster::open(options["-ssa"])?;
        let (width, height) = raster.dimensions();
        cells = width as u64 * height as u64;
        let mut mask = options
            .get("-mask")
            .map(|path| Raster::open(path))
            .transpose()?;
        if let Some(mask) = &mask {
            raster.check_threshold_mask(mask)?;
        }
        if tiled {
            drop(reading);
            timings.read = total.elapsed();
            let run = threshold_tiled::run(&mut raster, mask, options["-src"], cutoff, &execution)?;
            timings.read += run.read;
            timings.add("Threshold", run.compute);
            timings.write = run.write;
        } else {
            let areas = raster.elevations()?;
            let mask = mask.as_mut().map(Raster::elevations).transpose()?;
            drop(reading);
            timings.read = total.elapsed();
            let nodata = raster.nodata();
            output(
                &mut timings,
                &raster,
                "-src",
                Product::ShortRows(
                    &|row, out| {
                        let range = row * width..row * width + out.len();
                        threshold(
                            &areas[range.clone()],
                            nodata,
                            cutoff,
                            mask.as_ref().map(|m| &m[range]),
                            out,
                        );
                    },
                    STREAM_NODATA,
                ),
            )?;
        }
    } else if tiled && command == "pipeline" {
        let run = tiled_pipeline::run(
            &options,
            &execution,
            check_contamination,
            cutoff,
            cog_request.as_ref(),
        )?;
        cells = run.cells;
        timings.read = run.open + run.read;
        timings.write = run.write;
        timings.add("Pipeline", run.compute);
    } else if tiled && command == "d8flowdir" {
        let raster = Raster::open(options["-fel"])?;
        let run = d8flowdir_tiled::run(raster, options["-p"], options["-sd8"], &execution)?;
        cells = run.cells as u64;
        timings.read = run.read;
        timings.write = run.write;
        timings.add("D8FlowDir", run.compute);
    } else if tiled && command == "aread8" {
        let mut area = AreaOptions::new(check_contamination);
        if exact_area {
            area = area.with_arithmetic(Arithmetic::Exact);
        }
        let outcome = tiled_aread8::run(options["-p"], options["-ad8"], nc_path, area, &execution)?;
        cells = outcome.cells;
        timings.read = outcome.open;
        timings.add("AreaD8", outcome.compute);
        timings.write = outcome.write;
        report_tiled(&outcome, &execution);
    } else if tiled && matches!(command, "dinfflowdir" | "areadinf") {
        cells = tiled_dinf::run(command, &options, &execution, &mut timings)?;
    } else if tiled {
        let reading = profile::span("read");
        let mut raster = Raster::open(options["-z"])?;
        let (width, height) = raster.dimensions();
        cells = width as u64 * height as u64;
        drop(reading);
        timings.read = total.elapsed();
        tiled_pitremove(&mut raster, &options, execution, &mut timings)?;
    } else if command == "aread8" {
        let reading = profile::span("read");
        let mut raster = Raster::open(options["-p"])?;
        let grid = raster.grid()?;
        cells = grid.cells() as u64;
        let direction = raster.directions()?;
        drop(reading);
        timings.read = total.elapsed();
        write_area(&mut timings, &raster, grid, &direction, None)?;
    } else if command == "areadinf" {
        let reading = profile::span("read");
        let mut raster = Raster::open(options["-ang"])?;
        let grid = raster.grid()?;
        cells = grid.cells() as u64;
        let angles = raster.elevations()?;
        let spacing = raster.spacing()?;
        let weights = options
            .get("-wg")
            .map(|path| -> Result<_> {
                let mut weights = Raster::open(path)?;
                raster.check_grid_spacing(&weights, "AreaDinf weights")?;
                weights.elevations()
            })
            .transpose()?;
        let true_cells = sca_cells(&raster)?;
        drop(reading);
        timings.read = total.elapsed();
        write_sca(
            &mut timings,
            &raster,
            grid,
            &angles,
            raster.nodata(),
            &spacing,
            true_cells.as_deref(),
            weights.as_deref(),
        )?;
    } else {
        let fill = !matches!(command, "d8flowdir" | "dinfflowdir");
        let mut valid: Vec<u64> = Vec::new();
        let reading = profile::span("read");
        let mut raster = Raster::open(options[if fill { "-z" } else { "-fel" }])?;
        let true_cells = sca_cells(&raster)?;
        let (width, height) = raster.dimensions();
        cells = width as u64 * height as u64;
        {
            let grid = raster.grid()?;
            let nodata = raster.nodata();
            let mut elevations = raster.elevations()?;
            let mask = if let Some(path) = options.get("-depmask") {
                let mut mask = Raster::open(path)?;
                raster.check_mask(&mask)?;
                Some(mask.mask()?)
            } else {
                None
            };
            let spacing = if command == "pitremove" {
                Vec::new()
            } else {
                raster.spacing()?
            };
            drop(reading);
            timings.read = total.elapsed();
            if fill {
                let start = Instant::now();
                let span = profile::span("pitremove");
                pit_remove(
                    grid,
                    &mut elevations,
                    nodata,
                    options.contains_key("-4"),
                    mask.as_deref(),
                );
                drop(mask);
                drop(span);
                timings.stage("PitRemove", start);
                output(
                    &mut timings,
                    &raster,
                    "-fel",
                    Product::Float(&elevations, FEL_NODATA),
                )?;
                if cog_request.is_some() {
                    let elevations = &elevations;
                    write_cog(
                        &mut timings,
                        &raster,
                        CogProduct::FilledDem,
                        &|cells, slab| {
                            for (out, &z) in slab.iter_mut().zip(&elevations[cells]) {
                                *out = cog::filled_value(z);
                            }
                        },
                    )?;
                    // The DEM's valid cells, for edge contamination: the
                    // filled grid becomes flat scratch below.
                    let start = Instant::now();
                    valid = elevations
                        .par_chunks(64)
                        .map(|cells| {
                            cells
                                .iter()
                                .enumerate()
                                .fold(0u64, |bits, (i, &z)| bits | u64::from(z != FEL_NODATA) << i)
                        })
                        .collect();
                    timings.add("COG valid cells", start.elapsed());
                }
            }
            if dinf_pipeline || command == "dinfflowdir" {
                let start = Instant::now();
                let span = profile::span("dinfflowdir");
                let flow = dinf_flow(
                    grid,
                    elevations,
                    if fill { FEL_NODATA } else { nodata },
                    &spacing,
                    options.contains_key("-slp"),
                );
                drop(span);
                timings.stage("DinfFlowDir", start);
                if let Some(slope) = flow.slope {
                    output(
                        &mut timings,
                        &raster,
                        "-slp",
                        Product::Float(&slope, SCALAR_NODATA),
                    )?;
                }
                output(
                    &mut timings,
                    &raster,
                    "-ang",
                    Product::Float(&flow.angle, ANGLE_NODATA),
                )?;
                if dinf_pipeline {
                    write_sca(
                        &mut timings,
                        &raster,
                        grid,
                        &flow.angle,
                        ANGLE_NODATA,
                        &spacing,
                        true_cells.as_deref(),
                        None,
                    )?;
                }
            } else if command != "pitremove" {
                let start = Instant::now();
                let span = profile::span("d8flowdir.steep");
                let steep = d8_steep(
                    grid,
                    &elevations,
                    if fill { FEL_NODATA } else { nodata },
                    &spacing,
                );
                drop(span);
                let mut compute = start.elapsed();
                // TauDEM writes sd8 before routing flats. Streaming it by rows here
                // keeps a whole-grid slope buffer out of memory.
                output(
                    &mut timings,
                    &raster,
                    "-sd8",
                    Product::FloatRows(
                        &|row, out: &mut [f32]| steep.slope_rows(&elevations, row, out),
                        SCALAR_NODATA,
                    ),
                )?;
                let start = Instant::now();
                let span = profile::span("d8flowdir.flats");
                // The filled grid is no longer needed and becomes flat scratch.
                let direction = steep.resolve_flats(Surface::Owned(elevations));
                drop(span);
                compute += start.elapsed();
                timings.add("D8FlowDir", compute);
                output(&mut timings, &raster, "-p", Product::Direction(&direction))?;
                if command == "pipeline" {
                    write_cog(
                        &mut timings,
                        &raster,
                        CogProduct::FlowDirection,
                        &|cells, slab| {
                            for (out, &code) in slab.iter_mut().zip(&direction[cells]) {
                                *out = cog::direction_value(code);
                            }
                        },
                    )?;
                    let valid = cog_request.is_some().then_some(valid.as_slice());
                    write_area(&mut timings, &raster, grid, &direction, valid)?;
                }
            }
        }
    }
    println!(
        "Read time: {:.6}\nCompute time: {:.6}\nWrite time: {:.6}\nTotal time: {:.6}",
        timings.read.as_secs_f64(),
        timings.compute.as_secs_f64(),
        timings.write.as_secs_f64(),
        total.elapsed().as_secs_f64()
    );
    if let Some(path) = options.get("--profile-json") {
        let json = profile::report().to_json(
            &[
                ("tool", profile::quote("taudem-fast")),
                ("version", profile::quote(env!("CARGO_PKG_VERSION"))),
                ("command", profile::quote(command)),
                (
                    "argv",
                    format!(
                        "[{}]",
                        argv.iter()
                            .map(|a| profile::quote(a))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ),
                ("threads", rayon::current_num_threads().to_string()),
                ("cells", cells.to_string()),
                ("read_s", format!("{:.6}", timings.read.as_secs_f64())),
                ("compute_s", format!("{:.6}", timings.compute.as_secs_f64())),
                ("write_s", format!("{:.6}", timings.write.as_secs_f64())),
                ("total_s", format!("{:.6}", total.elapsed().as_secs_f64())),
            ],
            cells as usize,
        );
        std::fs::write(path, json).map_err(|error| format!("writing {path}: {error}"))?;
    }
    Ok(())
}

/// The process baseline of an in-memory run (image, thread stacks, decoder
/// tables), below the per-cell estimate.
const IN_MEMORY_BASELINE: u64 = 48 << 20;

/// Peak working set per cell of each in-memory command above
/// [`IN_MEMORY_BASELINE`], rounded up from `--profile-json` runs at 8
/// threads: pitremove 5.8-6.5 (Muncie, Spring Creek, the RAS 7.0 mosaic,
/// ELC), d8flowdir 8.6-9.7, aread8 6.5-7.1, pipeline 8.6-9.7 (ELC 9.1).
/// A depression mask adds a byte per cell while PitRemove runs.
fn in_memory_bytes(command: &str, cells: u64, has_mask: bool) -> u64 {
    let per_cell = match command {
        "pitremove" => 6.5 + if has_mask { 1.0 } else { 0.0 },
        "aread8" => 7.5,
        "dinfflowdir" => 40.0,
        // Float64 areas.
        "areadinf --geodesic-area" => 22.0,
        "areadinf" => {
            if has_mask {
                22.0
            } else {
                18.0
            }
        }
        "threshold" => {
            if has_mask {
                10.0
            } else {
                6.0
            }
        }
        _ => 10.0,
    };
    IN_MEMORY_BASELINE + (cells as f64 * per_cell) as u64
}

/// Whether `command` runs tiled: `--mode tiled`; `--mode auto` when the
/// in-memory estimate exceeds the budget, the raster exceeds the in-memory
/// 32-bit cell index, or `--exact-area` asks for tiled arithmetic.
fn wants_tiled(
    command: &str,
    options: &HashMap<&str, &str>,
    execution: &ExecutionOptions,
) -> Result<bool> {
    if command == "streamnet" {
        if execution.mode == ExecutionMode::Tiled {
            return Err("streamnet supports only in-memory execution".into());
        }
        return Ok(false);
    }
    let exact = options.contains_key("--exact-area");
    let dinf = options.contains_key("--dinf");
    match execution.mode {
        ExecutionMode::Tiled if dinf => Err("pipeline --dinf requires in-memory execution".into()),
        ExecutionMode::Tiled => Ok(true),
        ExecutionMode::InMemory if exact => {
            Err("--exact-area requires tiled execution (--mode tiled or auto)".into())
        }
        ExecutionMode::InMemory => Ok(false),
        ExecutionMode::Auto if exact => Ok(true),
        ExecutionMode::Auto => {
            let input = options[match command {
                "d8flowdir" | "dinfflowdir" => "-fel",
                "aread8" => "-p",
                "areadinf" => "-ang",
                "threshold" => "-ssa",
                _ => "-z",
            }];
            let raster =
                open_raster_lazy(input).map_err(|error| format!("opening {input}: {error}"))?;
            let cells = raster.width() as u64 * raster.height() as u64;
            let estimate = in_memory_bytes(
                if options.contains_key("--dinf") {
                    "dinfflowdir"
                } else if options.contains_key("--geodesic-area") {
                    "areadinf --geodesic-area"
                } else {
                    command
                },
                cells,
                options.contains_key("-depmask")
                    || options.contains_key("-mask")
                    || options.contains_key("-wg"),
            );
            let budget = execution.memory_budget();
            let tiled = cells > u64::from(u32::MAX) || estimate > budget;
            if tiled && dinf {
                return Err(format!(
                    "pipeline --dinf exceeds the in-memory cell limit or memory budget (estimated {:.0} MiB, budget {:.0} MiB); use tiled delineate or the standalone D-infinity commands",
                    estimate as f64 / (1u64 << 20) as f64,
                    budget as f64 / (1u64 << 20) as f64,
                ).into());
            }
            println!(
                "Mode: {} (in-memory estimate {:.0} MiB, budget {:.0} MiB)",
                if tiled { "tiled" } else { "in-memory" },
                estimate as f64 / (1u64 << 20) as f64,
                budget as f64 / (1u64 << 20) as f64
            );
            Ok(tiled)
        }
    }
}

fn tiled_pitremove(
    raster: &mut Raster,
    flags: &HashMap<&str, &str>,
    mut execution: ExecutionOptions,
    timings: &mut Timings,
) -> Result<()> {
    let (width, height) = raster.dimensions();
    let four_way = flags.contains_key("-4");
    let mut mask = flags
        .get("-depmask")
        .map(|path| Raster::open(path))
        .transpose()?;
    if let Some(mask) = &mask {
        raster.check_mask(mask)?;
    }
    let nodata = raster.nodata();
    let budget = execution.memory_budget();
    let mut side = execution
        .tile_size
        .unwrap_or_else(|| auto_tile_size(width as u64 * height as u64, budget));
    let native = raster.block_size();
    let mut fallback: Option<PitRemovePlan> = None;
    let plan = loop {
        let spec = if execution.tile_size.is_some() {
            TileSpec::new(width, height, side, side)?
        } else {
            let aligned = TileSpec::aligned(width, height, side, native)?;
            let (w, h) = aligned.tile_size();
            if w.max(h) > side.saturating_mul(2).min(taudem_fast::MAX_TILE) {
                TileSpec::new(width, height, side, side)?
            } else {
                aligned
            }
        };
        let block = io::block_size_for(&spec);
        let (w, h) = spec.tile_size();
        // Regions with unaligned edges can leave partial TIFF blocks in
        // the writer at the active row and around tiles still in flight.
        let unaligned = (spec.tiles_x() > 1 && !w.is_multiple_of(block))
            || (spec.tiles_y() > 1 && !h.is_multiple_of(block));
        let writer_reserve = if unaligned {
            ((width + (w + h) * 2 * rayon::current_num_threads()) * block * 4) as u64
        } else {
            0
        };
        // A striped DEM's halos come from full-width bands the reader keeps.
        let bands = io::band_bytes(raster, w, h);
        execution.max_memory = Some(budget.saturating_sub(writer_reserve + bands));
        match PitRemovePlan::new(spec, &execution, nodata, four_way, mask.is_some()) {
            Ok(plan) => {
                if execution.tile_size.is_some()
                    || plan.workers() >= rayon::current_num_threads().min(spec.tile_count())
                {
                    break plan;
                }
                if fallback
                    .as_ref()
                    .is_none_or(|best| plan.workers() > best.workers())
                {
                    fallback = Some(plan);
                }
                if side == 16 {
                    break fallback.expect("the current layout fits");
                }
            }
            Err(error) if execution.tile_size.is_some() || side == 16 => {
                break fallback.ok_or(error)?;
            }
            Err(_) => {}
        }
        side = (side / 2).max(16);
    };
    let spec = plan.spec();
    let (tile_width, tile_height) = spec.tile_size();
    println!(
        "PitRemove mode: tiled ({tile_width}x{tile_height}, {} workers)",
        plan.workers()
    );
    let solved = {
        let dem = raster.tile_reader()?;
        let mask = mask.as_mut().map(Raster::tile_reader).transpose()?;
        plan.solve(|halo, elevations, flags| {
            dem.halo(&halo, elevations)?;
            if let (Some(reader), Some(flags)) = (&mask, flags) {
                reader.mask(halo.core, flags)?;
            }
            Ok(())
        })?
    };
    let output = flags["-fel"];
    let write = Instant::now();
    let writer = io::tile_writer::<f32>(output, &raster.header, &spec, f64::from(FEL_NODATA), 8)?;
    let stats = io::write_fel_tiles(solved, writer)
        .map_err(|error| format!("writing {output}: {error}"))?;
    // Pass 2 includes overlapped compression and writing. Count only the
    // non-overlapping writer setup and drain in the summary write time.
    timings.write += write.elapsed().saturating_sub(stats.pass2);
    timings.add("PitRemove", stats.pass1 + stats.graph + stats.pass2);
    println!(
        "PitRemove Pass 1 time: {:.6}\nPitRemove graph time: {:.6}\nPitRemove Pass 2 time: {:.6}\nPitRemove empty tiles: {}\nPitRemove spilled tiles: {} ({} layer writes, {} bytes)",
        stats.pass1.as_secs_f64(),
        stats.graph.as_secs_f64(),
        stats.pass2.as_secs_f64(),
        stats.empty_tiles,
        stats.spilled_tiles,
        stats.cache.spill_writes,
        stats.cache.spill_write_bytes
    );
    stats.cache.record_profile();
    Ok(())
}

/// Prints the tiled run's plan and counters and records them for `--profile-json`.
fn report_tiled(outcome: &tiled_aread8::Outcome, execution: &ExecutionOptions) {
    let (plan, stats) = (&outcome.plan, &outcome.stats);
    let mib = |bytes: u64| bytes as f64 / (1u64 << 20) as f64;
    let (tw, th) = plan.spec.tile_size();
    println!(
        "Tiled AreaD8: {} tiles of {tw} x {th}, {} workers, budget {:.0} MiB (workers {:.0} MiB each, cache {:.0} MiB)",
        stats.tiles,
        stats.workers,
        mib(plan.budget),
        mib(plan.worker_bytes),
        mib(plan.cache_bytes)
    );
    let g = &stats.graph;
    println!(
        "Perimeter graph: {} exits, {} entries, {} edges, {} with inflow, {} nodata, {} on cycles, {:.1} MiB; max area {}",
        g.nodes,
        g.entries,
        g.edges,
        g.inflow_nodes,
        g.poisoned_nodes,
        g.cycle_nodes,
        mib(g.bytes),
        g.max_area
    );
    println!(
        "f32 replay: {} exits over 2^24 in {} tiles, {} steps, {} operands ({:.3} s)",
        g.replay_nodes, g.replay_tiles, g.replay_steps, g.replay_operands, g.replay_seconds
    );
    println!(
        "Passes: pass 1 {:.3} s, solve {:.3} s, pass 2 {:.3} s",
        stats.pass1_seconds, stats.solve_seconds, stats.pass2_seconds
    );
    if let Some(store) = &stats.store {
        println!(
            "Tile cache: peak resident {:.1} MiB, peak spilled {:.1} MiB ({} spill writes), scratch {}",
            mib(store.peak_resident_bytes),
            mib(store.peak_spilled_bytes),
            store.spill_writes,
            execution.scratch_dir().display()
        );
    }
    stats.record_profile();
    outcome.writer.record_profile("ad8");
    if let Some(writer) = &outcome.unchecked_writer {
        writer.record_profile("ad8_nc");
    }
    profile::count("aread8.plan.budget_bytes", plan.budget);
    profile::count("aread8.plan.worker_bytes", plan.worker_bytes);
    profile::count("aread8.plan.cache_bytes", plan.cache_bytes);
    profile::count("aread8.plan.graph_bytes", plan.graph_bytes);
    profile::count("aread8.tile_size", tw as u64);
}

#[derive(Default)]
struct Timings {
    read: Duration,
    compute: Duration,
    write: Duration,
}

impl Timings {
    fn stage(&mut self, name: &str, start: Instant) {
        self.add(name, start.elapsed());
    }

    fn add(&mut self, name: &str, elapsed: Duration) {
        self.compute += elapsed;
        println!("{name} compute time: {:.6}", elapsed.as_secs_f64());
    }
}
