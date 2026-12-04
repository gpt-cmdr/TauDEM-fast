// SPDX-License-Identifier: GPL-3.0-only
//! Records the source revision and the locked terrio revision for
//! `taudem-fast delineate --receipt-json`.
//!
//! `TAUDEM_FAST_GIT_SHA` set at build time (for builds from a source archive)
//! takes precedence over `git rev-parse HEAD`; without either it is
//! `unknown`.

use std::path::Path;
use std::process::Command;

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let manifest = Path::new(&manifest);
    println!("cargo:rerun-if-env-changed=TAUDEM_FAST_GIT_SHA");
    let sha = std::env::var("TAUDEM_FAST_GIT_SHA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let output = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(manifest)
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=TAUDEM_FAST_GIT_SHA={sha}");
    if let Some(git) = git_dir(manifest) {
        for name in ["HEAD", "packed-refs"] {
            println!("cargo:rerun-if-changed={}", git.join(name).display());
        }
        if let Ok(head) = std::fs::read_to_string(git.join("HEAD"))
            && let Some(reference) = head.trim().strip_prefix("ref: ")
        {
            println!("cargo:rerun-if-changed={}", git.join(reference).display());
        }
    }

    let lock = manifest.join("Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let terrio = std::fs::read_to_string(&lock)
        .ok()
        .and_then(|text| {
            let pkg = text
                .split("[[package]]")
                .find(|package| package.contains("name = \"taudem-fast-terrio\""))
                .or_else(|| {
                    text.split("[[package]]")
                        .find(|package| package.contains("name = \"terrio\""))
                })?;
            let name = pkg
                .lines()
                .find_map(|line| line.trim().strip_prefix("name = \""))
                .map(|v| v.trim_end_matches('"'))
                .unwrap_or("terrio");
            let version = pkg
                .lines()
                .find_map(|line| line.trim().strip_prefix("version = \""))
                .map(|v| v.trim_end_matches('"'));
            let source = pkg
                .lines()
                .find_map(|line| line.trim().strip_prefix("source = \""))
                .map(|v| v.trim_end_matches('"'));
            match (version, source) {
                (Some(v), Some(s)) if s.starts_with("registry+") => {
                    Some(format!("{name} {v} ({s})"))
                }
                (_, Some(s)) => Some(s.to_string()),
                (Some(v), None) => Some(format!("{name} {v}")),
                (None, None) => None,
            }
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=TAUDEM_FAST_TERRIO_SOURCE={terrio}");
}

/// The repository's `.git` directory, when the crate is in a checkout.
fn git_dir(start: &Path) -> Option<std::path::PathBuf> {
    let mut dir = Some(start);
    while let Some(d) = dir {
        let git = d.join(".git");
        if git.is_dir() {
            return Some(git);
        }
        dir = d.parent();
    }
    None
}
