//! Stamp the build with the current git short SHA (plus `-dirty` if the working
//! tree has uncommitted changes), exposed as the `MOTH_BUILD` env at compile
//! time. Falls back to "unknown" when git isn't available. This lets a launch
//! banner identify exactly which dylib is running from a captured log.
use std::process::Command;

fn main() {
    let sha = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| !o.stdout.is_empty());

    let build = if dirty { format!("{sha}-dirty") } else { sha };
    println!("cargo:rustc-env=MOTH_BUILD={build}");
    // Re-stamp when HEAD moves or the index changes.
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/index");
}
