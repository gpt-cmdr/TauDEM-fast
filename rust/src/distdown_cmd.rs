// SPDX-License-Identifier: GPL-3.0-only
//! `taudem-fast dinfdistdown`: TauDEM's DinfDistDown, in memory or tiled.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use taudem_fast::area_tiled::AreaOptions;
use taudem_fast::distdown::{
    DISTANCE_NODATA, DistDownInput, Distance, Statistic, bytes_per_cell, try_dinf_dist_down,
};
use taudem_fast::distdown_tiled::{DistDownOptions, DistDownTiles, border_bytes};
use taudem_fast::pipeline_tiled::{self, plan};
use taudem_fast::profile;
use taudem_fast::tiling::{self, ExecutionMode, ExecutionOptions, TileCache, TileId, workers};

use crate::io::{Product, Raster, Result, band_bytes, tile_writer, write};

pub const HELP: &str = "\
taudem-fast dinfdistdown -ang ANGLES -src STREAMS -dd DISTANCE [-fel FILLED]
                         [-m ave|max|min h|v|p|s] [-wg WEIGHTS] [-nc]
                         [--mode auto|in-memory|tiled] [--max-memory BYTES]
                         [--tile-size CELLS] [--scratch-dir DIR]
                         [--profile-json PATH]

dinfdistdown measures the distance from each cell down to the stream along
D-infinity flow paths, as TauDEM's DinfDistDown does. -m takes one statistic
(ave, max or min over the split flow) and one distance (h horizontal, v
vertical, p Pythagoras, s surface), in either order; the default is ave h.
'-m ave v' is Height Above Nearest Drainage (HAND). -fel is required for v,
p and s. -wg weights the horizontal step (ignored for v, as in TauDEM). A
cell is on the stream where the STREAMS sample is >= 1. -nc keeps cells whose
flow path leaves the grid or meets nodata. The output nodata is
-3.4028235e38. --mode auto (the default) runs in memory when the estimated
working set fits the memory budget (--max-memory, default as for the other
commands) and tiled otherwise; --mode tiled keeps tiles in a bounded cache
that spills to --scratch-dir. Both give bit-identical results. --mode
in-memory refuses a raster whose estimate exceeds the budget. Flow angles
that contain a cycle are refused before any output is written; C++ TauDEM
leaves the cells on or draining into it nodata. -slp (accepted but unused by
C++ TauDEM) is refused.";

const PATH_FLAGS: [&str; 5] = ["-ang", "-fel", "-src", "-dd", "-wg"];

pub fn run(args: &[String]) -> Result<()> {
    let total = Instant::now();
    let mut paths: HashMap<&str, String> = HashMap::new();
    let mut method: Option<(Statistic, Distance)> = None;
    let mut check_contamination = true;
    let mut profile_path: Option<String> = None;
    let mut mode: Option<String> = None;
    let mut max_memory: Option<String> = None;
    let mut tile_size: Option<String> = None;
    let mut scratch_dir: Option<String> = None;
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
            "--tile-size" => {
                once(tile_size.is_some(), flag)?;
                tile_size = Some(it.next().ok_or("--tile-size needs a value")?.clone());
            }
            "--scratch-dir" => {
                once(scratch_dir.is_some(), flag)?;
                scratch_dir = Some(it.next().ok_or("--scratch-dir needs a path")?.clone());
            }
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "-slp" => {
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
        "--tile-size" => tile_size.as_deref(),
        "--scratch-dir" => scratch_dir.as_deref(),
        _ => None,
    })?;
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
    let (width, height) = ang.dimensions();
    let cells = width as u64 * height as u64;
    let weighted = paths.contains_key("-wg") && distance != Distance::Vertical;
    let estimate = IN_MEMORY_BASELINE + cells * bytes_per_cell(distance, weighted);
    let budget = execution.memory_budget();
    let too_many = cells > u64::from(u32::MAX);
    let over = estimate > budget;
    let tiled = match execution.mode {
        ExecutionMode::Tiled => true,
        ExecutionMode::InMemory => {
            if too_many {
                return Err(format!(
                    "dinfdistdown has {cells} cells, above the in-memory limit of {} (2^32 - 1) cells; use --mode tiled",
                    u32::MAX
                )
                .into());
            }
            if over {
                return Err(format!(
                    "dinfdistdown needs an estimated {:.0} MiB in memory, above the {:.0} MiB budget; raise --max-memory or use --mode tiled",
                    estimate as f64 / (1u64 << 20) as f64,
                    budget as f64 / (1u64 << 20) as f64,
                )
                .into());
            }
            false
        }
        ExecutionMode::Auto => {
            let limit = if too_many {
                format!("; {cells} cells exceed the in-memory limit of 2^32 - 1")
            } else {
                String::new()
            };
            println!(
                "Mode: {} (in-memory estimate {:.0} MiB, budget {:.0} MiB{limit})",
                if over || too_many {
                    "tiled"
                } else {
                    "in-memory"
                },
                estimate as f64 / (1u64 << 20) as f64,
                budget as f64 / (1u64 << 20) as f64
            );
            over || too_many
        }
    };
    let method = Method {
        distance,
        statistic,
        check_contamination,
    };
    if tiled {
        drop(reading);
        run_tiled(&paths, ang, method, &execution)?;
    } else {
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
    }

    if let Some(path) = profile_path {
        let json = profile::report().to_json(
            &[
                ("tool", profile::quote("taudem-fast")),
                ("version", profile::quote(env!("CARGO_PKG_VERSION"))),
                ("command", profile::quote("dinfdistdown")),
                (
                    "mode",
                    profile::quote(if tiled { "tiled" } else { "in-memory" }),
                ),
                (
                    "threads",
                    if tiled {
                        workers::threads()
                    } else {
                        rayon::current_num_threads()
                    }
                    .to_string(),
                ),
                ("cells", cells.to_string()),
                ("total_s", format!("{:.6}", total.elapsed().as_secs_f64())),
            ],
            cells as usize,
        );
        std::fs::write(&path, json).map_err(|e| format!("writing {path}: {e}"))?;
    }
    Ok(())
}

struct Method {
    distance: Distance,
    statistic: Statistic,
    check_contamination: bool,
}

/// Reads one input raster tile by tile into the run's layers.
fn load(
    raster: &mut Raster,
    spec: tiling::TileSpec,
    threads: usize,
    put: impl Fn(TileId, Vec<f32>) -> tiling::Result<()> + Sync,
) -> Result<()> {
    let reader = raster.tile_reader()?;
    workers::run::<()>(threads, spec.tile_count(), |_, index| {
        let id = spec.id_at(index);
        let window = spec.halo(id, 0);
        let mut values = vec![0.0; window.core.cells()];
        reader.halo(&window, &mut values)?;
        put(id, values)?;
        Ok(0)
    })?;
    Ok(())
}

/// The tiled run: inputs, states and results live in a tile cache bounded
/// by the memory budget, spilling to the scratch directory.
fn run_tiled(
    paths: &HashMap<&str, String>,
    mut ang: Raster,
    method: Method,
    execution: &ExecutionOptions,
) -> Result<()> {
    let reading = profile::span("read");
    let Method {
        distance,
        statistic,
        check_contamination,
    } = method;
    let (width, height) = ang.dimensions();
    let spacing = ang.spacing()?;
    let mut src = Raster::open(&paths["-src"])?;
    ang.check_grid_spacing(&src, "DinfDistDown streams")?;
    let mut fel = paths
        .get("-fel")
        .filter(|_| distance != Distance::Horizontal)
        .map(|path| Raster::open(path))
        .transpose()?;
    if let Some(fel) = &fel {
        ang.check_grid_spacing(fel, "DinfDistDown elevations")?;
    }
    let mut wg = paths
        .get("-wg")
        .filter(|_| distance != Distance::Vertical)
        .map(|path| Raster::open(path))
        .transpose()?;
    if let Some(wg) = &wg {
        ang.check_grid_spacing(wg, "DinfDistDown weights")?;
    }
    let threads = workers::threads();
    // The fused pipeline's plan sizes the tiles, workers and cache. Its
    // worker estimate covers the tiled distance's buffers (checked below at
    // compile time); the perimeter tables are reserved on top of it.
    let area = AreaOptions::new(check_contamination);
    let layout = |execution: &ExecutionOptions| {
        plan(
            width,
            height,
            execution,
            ang.block_size(),
            threads,
            &area,
            1,
        )
    };
    let reserve = |spec: tiling::TileSpec| {
        let (w, h) = spec.tile_size();
        let read = [Some(&ang), Some(&src), fel.as_ref(), wg.as_ref()]
            .into_iter()
            .flatten()
            .map(|raster| band_bytes(raster, w, h))
            .max()
            .unwrap_or(0);
        border_bytes(spec) + read
    };
    let budget = execution.memory_budget();
    let reduced =
        ExecutionOptions {
            max_memory: Some(budget.checked_sub(reserve(layout(execution)?.spec)).ok_or(
                "--max-memory is too small for the distance perimeters and reader buffers",
            )?),
            ..execution.clone()
        };
    let plan = layout(&reduced)?;
    let spec = plan.spec;
    let committed = plan.writer_bytes
        + plan.reserve_bytes
        + plan.perimeter_bytes
        + plan.workers as u64 * plan.worker_bytes
        + reserve(spec);
    let cache_bytes = plan.cache_bytes.min(
        budget
            .checked_sub(committed)
            .ok_or("--max-memory is too small for the distance tile plan")?,
    );
    profile::count("dinfdistdown.tiled.tile_size", spec.tile_size().0 as u64);
    profile::count("dinfdistdown.tiled.workers", plan.workers as u64);
    profile::count("dinfdistdown.tiled.cache_bytes", cache_bytes);
    let cache = TileCache::new(execution.cache_config(cache_bytes));
    let tiles = DistDownTiles::new(
        spec,
        &cache,
        DistDownOptions {
            distance,
            statistic,
            check_contamination,
            angle_nodata: ang.nodata(),
            elevation_nodata: fel.as_ref().map(Raster::nodata),
            weight_nodata: wg.as_ref().map(Raster::nodata),
        },
    )?;
    load(&mut ang, spec, plan.workers, |id, values| {
        tiles.put_angles(id, values)
    })?;
    load(&mut src, spec, plan.workers, |id, values| {
        tiles.put_streams(id, &values)
    })?;
    if let Some(fel) = &mut fel {
        load(fel, spec, plan.workers, |id, values| {
            tiles.put_elevations(id, values)
        })?;
    }
    if let Some(wg) = &mut wg {
        load(wg, spec, plan.workers, |id, values| {
            tiles.put_weights(id, values)
        })?;
    }
    drop((src, fel, wg));
    drop(reading);

    let compute = profile::span("dinfdistdown");
    // A cycle is refused here, before the output is created.
    let result = tiles.solve(plan.workers, &spacing)??;
    drop(compute);

    let writing = profile::span("write");
    let out = tile_writer::<f32>(
        &paths["-dd"],
        &ang.header,
        &spec,
        f64::from(DISTANCE_NODATA),
        2 * plan.workers,
    )?;
    workers::run::<()>(plan.workers, spec.tile_count(), |_, index| {
        let id = spec.id_at(index);
        out.submit_region(spec.rect(id), &result.take(id)?)?;
        Ok(0)
    })?;
    out.finish()?.record_profile("dinfdistdown");
    drop(writing);
    cache.stats().record_profile();
    Ok(())
}

// The plan reused by `run_tiled` budgets at least the tiled driver's worker
// buffers per halo cell.
const _: () = assert!(
    taudem_fast::distdown_tiled::WORKER_BYTES_PER_CELL <= pipeline_tiled::WORKER_BYTES_PER_CELL
);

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
