// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast dinfdistdown`: TauDEM's DinfDistDown, in memory.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use taudem_fast::distdown::{
    DISTANCE_NODATA, DistDownInput, Distance, Statistic, bytes_per_cell, try_dinf_dist_down,
};
use taudem_fast::profile;
use taudem_fast::tiling::{ExecutionMode, ExecutionOptions};

use crate::io::{Product, Raster, Result, write};

pub const HELP: &str = "\
taudem-fast dinfdistdown -ang ANGLES -src STREAMS -dd DISTANCE [-fel FILLED]
                         [-m ave|max|min h|v|p|s] [-wg WEIGHTS] [-nc]
                         [--mode auto|in-memory] [--max-memory BYTES]
                         [--profile-json PATH]

dinfdistdown measures the distance from each cell down to the stream along
D-infinity flow paths, as TauDEM's DinfDistDown does. -m takes one statistic
(ave, max or min over the split flow) and one distance (h horizontal, v
vertical, p Pythagoras, s surface), in either order; the default is ave h.
'-m ave v' is Height Above Nearest Drainage (HAND). -fel is required for v,
p and s. -wg weights the horizontal step (ignored for v, as in TauDEM). A
cell is on the stream where the STREAMS sample is >= 1. -nc keeps cells whose
flow path leaves the grid or meets nodata. The output nodata is
-3.4028235e38. It runs in memory only and refuses a raster whose estimated
working set exceeds the memory budget (--max-memory, default as for the other
commands). Flow angles that contain a cycle are refused before any output is
written; C++ TauDEM leaves the cells on or draining into it nodata. --mode
tiled, --tile-size, --scratch-dir and -slp (accepted but unused by C++
TauDEM) are refused.";

const PATH_FLAGS: [&str; 5] = ["-ang", "-fel", "-src", "-dd", "-wg"];

pub fn run(args: &[String]) -> Result<()> {
    let total = Instant::now();
    let mut paths: HashMap<&str, String> = HashMap::new();
    let mut method: Option<(Statistic, Distance)> = None;
    let mut check_contamination = true;
    let mut profile_path: Option<String> = None;
    let mut mode: Option<String> = None;
    let mut max_memory: Option<String> = None;
    let mut it = args.iter();
    let once = |set: bool, flag: &str| -> Result<()> {
        if set {
            Err(format!("dinfdistdown: {flag} is given more than once").into())
        } else {
            Ok(())
        }
    };
    while let Some(flag) = it.next() {
        let flag = flag.as_str();
        if let Some(&name) = PATH_FLAGS.iter().find(|&&f| f == flag) {
            let value = it.next().ok_or_else(|| format!("{flag} needs a path"))?;
            once(paths.contains_key(name), flag)?;
            paths.insert(name, value.clone());
            continue;
        }
        match flag {
            "-m" => {
                once(method.is_some(), flag)?;
                let mut statistic = None;
                let mut distance = None;
                for _ in 0..2 {
                    let word = it.next().ok_or("-m takes two words, such as '-m ave v'")?;
                    let (slot_is_set, ok) = match word.as_str() {
                        "ave" => (statistic.replace(Statistic::Average).is_some(), true),
                        "max" => (statistic.replace(Statistic::Maximum).is_some(), true),
                        "min" => (statistic.replace(Statistic::Minimum).is_some(), true),
                        "h" => (distance.replace(Distance::Horizontal).is_some(), true),
                        "v" => (distance.replace(Distance::Vertical).is_some(), true),
                        "p" => (distance.replace(Distance::Pythagoras).is_some(), true),
                        "s" => (distance.replace(Distance::Surface).is_some(), true),
                        _ => (false, false),
                    };
                    if !ok {
                        return Err(format!("unknown -m word: {word}").into());
                    }
                    if slot_is_set {
                        return Err(
                            "-m takes one statistic (ave, max or min) and one distance (h, v, p or s)"
                                .into(),
                        );
                    }
                }
                method = Some((statistic.expect("two words"), distance.expect("two words")));
            }
            "-nc" => {
                once(!check_contamination, flag)?;
                check_contamination = false;
            }
            "--profile-json" => {
                once(profile_path.is_some(), flag)?;
                profile_path = Some(it.next().ok_or("--profile-json needs a path")?.clone());
            }
            "--mode" => {
                once(mode.is_some(), flag)?;
                mode = Some(it.next().ok_or("--mode needs a value")?.clone());
            }
            "--max-memory" => {
                once(max_memory.is_some(), flag)?;
                max_memory = Some(it.next().ok_or("--max-memory needs a value")?.clone());
            }
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "--tile-size" | "--scratch-dir" | "-slp" => {
                return Err(format!("dinfdistdown does not support {flag}").into());
            }
            other => return Err(format!("dinfdistdown: unknown argument {other}\n\n{HELP}").into()),
        }
    }
    let (statistic, distance) = method.unwrap_or((Statistic::Average, Distance::Horizontal));
    for required in ["-ang", "-src", "-dd"] {
        if !paths.contains_key(required) {
            return Err(format!("dinfdistdown requires {required}\n\n{HELP}").into());
        }
    }
    if distance != Distance::Horizontal && !paths.contains_key("-fel") {
        return Err("dinfdistdown -m v, p and s require -fel".into());
    }
    let execution = ExecutionOptions::from_flags(|flag| match flag {
        "--mode" => mode.as_deref(),
        "--max-memory" => max_memory.as_deref(),
        _ => None,
    })?;
    if execution.mode == ExecutionMode::Tiled {
        return Err(
            "dinfdistdown supports only in-memory execution (--mode auto or in-memory)".into(),
        );
    }
    if let Some(profile) = &profile_path {
        for (flag, path) in &paths {
            if same_file(profile, path) {
                return Err(format!("--profile-json must not be the same file as {flag}").into());
            }
        }
    }
    profile::start();

    let reading = profile::span("read");
    let mut ang = Raster::open(&paths["-ang"])?;
    let grid = ang.grid()?;
    let weighted = paths.contains_key("-wg") && distance != Distance::Vertical;
    let estimate = IN_MEMORY_BASELINE + grid.cells() as u64 * bytes_per_cell(distance, weighted);
    let budget = execution.memory_budget();
    if estimate > budget {
        return Err(format!(
            "dinfdistdown needs an estimated {:.0} MiB in memory, above the {:.0} MiB budget; raise --max-memory or split the raster",
            estimate as f64 / (1u64 << 20) as f64,
            budget as f64 / (1u64 << 20) as f64,
        )
        .into());
    }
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
    let result = try_dinf_dist_down(&DistDownInput {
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
    })?;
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

/// The process baseline of an in-memory run, as in the other commands.
const IN_MEMORY_BASELINE: u64 = 48 << 20;

/// Whether two paths name the same file, including one not created yet.
fn same_file(a: &str, b: &str) -> bool {
    fn resolve(path: &str) -> Option<std::path::PathBuf> {
        let path = Path::new(path);
        if let Ok(full) = path.canonicalize() {
            return Some(full);
        }
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.canonicalize().ok()?,
            _ => std::env::current_dir().ok()?,
        };
        Some(parent.join(path.file_name()?))
    }
    match (resolve(a), resolve(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}
