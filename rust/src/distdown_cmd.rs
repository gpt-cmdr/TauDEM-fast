// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast dinfdistdown`: TauDEM's DinfDistDown, in memory.

use std::time::Instant;

use taudem_fast::distdown::{DISTANCE_NODATA, DistDownInput, Distance, Statistic, dinf_dist_down};
use taudem_fast::profile;

use crate::io::{Product, Raster, Result, write};

pub const HELP: &str = "\
taudem-fast dinfdistdown -ang ANGLES -src STREAMS -dd DISTANCE [-fel FILLED]
                         [-m ave|max|min h|v|p|s] [-wg WEIGHTS] [-nc]
                         [--profile-json PATH]

dinfdistdown measures the distance from each cell down to the stream along
D-infinity flow paths, as TauDEM's DinfDistDown does. -m takes a statistic
(ave, max or min over the split flow) and a distance (h horizontal, v
vertical, p Pythagoras, s surface), in either order; the default is ave h.
'-m ave v' is Height Above Nearest Drainage (HAND). -fel is required for v,
p and s. -wg weights the horizontal step (ignored for v). A cell is on the
stream where the STREAMS sample is >= 1. -nc keeps cells whose flow path
leaves the grid or meets nodata. The output nodata is -3.4028235e38.
It runs in memory; --mode, --max-memory and the other tiling options are
refused, and so is -slp (accepted but unused by C++ TauDEM).";

pub fn run(args: &[String]) -> Result<()> {
    let total = Instant::now();
    let mut paths: std::collections::HashMap<&str, String> = Default::default();
    let mut statistic = Statistic::Average;
    let mut distance = Distance::Horizontal;
    let mut check_contamination = true;
    let mut profile_path = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "-ang" | "-fel" | "-src" | "-dd" | "-wg" => {
                let value = it.next().ok_or_else(|| format!("{flag} needs a path"))?;
                paths.insert(
                    match flag.as_str() {
                        "-ang" => "-ang",
                        "-fel" => "-fel",
                        "-src" => "-src",
                        "-dd" => "-dd",
                        _ => "-wg",
                    },
                    value.clone(),
                );
            }
            "-m" => {
                for _ in 0..2 {
                    let word = it.next().ok_or("-m takes two words, such as '-m ave v'")?;
                    match word.as_str() {
                        "ave" => statistic = Statistic::Average,
                        "max" => statistic = Statistic::Maximum,
                        "min" => statistic = Statistic::Minimum,
                        "h" => distance = Distance::Horizontal,
                        "v" => distance = Distance::Vertical,
                        "p" => distance = Distance::Pythagoras,
                        "s" => distance = Distance::Surface,
                        other => return Err(format!("unknown -m word: {other}").into()),
                    }
                }
            }
            "-nc" => check_contamination = false,
            "--profile-json" => {
                profile_path = Some(it.next().ok_or("--profile-json needs a path")?.clone());
            }
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            other => return Err(format!("dinfdistdown: unknown argument {other}\n\n{HELP}").into()),
        }
    }
    for required in ["-ang", "-src", "-dd"] {
        if !paths.contains_key(required) {
            return Err(format!("dinfdistdown requires {required}\n\n{HELP}").into());
        }
    }
    if distance != Distance::Horizontal && !paths.contains_key("-fel") {
        return Err("dinfdistdown -m v, p and s require -fel".into());
    }
    profile::start();

    let reading = profile::span("read");
    let mut ang = Raster::open(&paths["-ang"])?;
    let grid = ang.grid()?;
    let angles = ang.elevations()?;
    let spacing = ang.spacing()?;
    let mut src = Raster::open(&paths["-src"])?;
    ang.check_grid_spacing(&src, "DinfDistDown streams")?;
    let streams = src.elevations()?;
    let fel = match paths
        .get("-fel")
        .filter(|_| distance != Distance::Horizontal)
    {
        Some(path) => {
            let mut fel = Raster::open(path)?;
            ang.check_grid_spacing(&fel, "DinfDistDown elevations")?;
            let nodata = fel.nodata();
            Some((fel.elevations()?, nodata))
        }
        None => None,
    };
    let weights = match paths.get("-wg").filter(|_| distance != Distance::Vertical) {
        Some(path) => {
            let mut w = Raster::open(path)?;
            ang.check_grid_spacing(&w, "DinfDistDown weights")?;
            let nodata = w.nodata();
            Some((w.elevations()?, nodata))
        }
        None => None,
    };
    drop(reading);

    let compute = profile::span("dinfdistdown");
    let result = dinf_dist_down(&DistDownInput {
        grid,
        angles: &angles,
        angle_nodata: ang.nodata(),
        elevations: fel.as_ref().map(|(z, nd)| (z.as_slice(), *nd)),
        streams: &streams,
        weights: weights.as_ref().map(|(w, nd)| (w.as_slice(), *nd)),
        spacing: &spacing,
        distance,
        statistic,
        check_contamination,
    });
    drop(compute);

    let writing = profile::span("write");
    write(
        &paths["-dd"],
        &ang.header,
        Product::Float(&result, DISTANCE_NODATA),
    )?;
    drop(writing);

    if let Some(path) = profile_path {
        let json = profile::report().to_json(
            &[
                ("tool", profile::quote("taudem-fast")),
                ("version", profile::quote(env!("CARGO_PKG_VERSION"))),
                ("command", profile::quote("dinfdistdown")),
                ("threads", rayon::current_num_threads().to_string()),
                ("cells", grid.cells().to_string()),
                ("total_s", format!("{:.6}", total.elapsed().as_secs_f64())),
            ],
            grid.cells(),
        );
        std::fs::write(&path, json).map_err(|e| format!("writing {path}: {e}"))?;
    }
    Ok(())
}
