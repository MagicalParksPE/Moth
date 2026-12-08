//! `moth-patcher` — turn a decrypted Phoenix app into a Moth-injected app.
//!
//! v0 performs the two binary transforms of milestone M1 on an extracted
//! `.app`:
//!   1. inject a weak `LC_LOAD_DYLIB` for the Moth loader into the main
//!      executable, and
//!   2. force the Phoenix access gate in `PhoenixFatClient` to return true.
//!
//! It does **not** yet copy in `libmoth.dylib`, write the plugin manifest,
//! re-sign, or re-zip to an `.ipa` — those are later steps (see the printed
//! checklist and docs/roadmap.md). Everything here is deterministic and
//! verified before writing.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use moth_patcher::{gate, pkg};

const DEFAULT_DYLIB_NAME: &str = "@executable_path/Frameworks/libmoth.dylib";
const DEFAULT_EXECUTABLE: &str = "Discord";
const FATCLIENT_REL: &str = "Frameworks/PhoenixFatClient.framework/PhoenixFatClient";

struct Args {
    app: Option<PathBuf>,
    executable: Option<PathBuf>,
    fatclient: Option<PathBuf>,
    build: String,
    dylib_name: String,
    dylib_file: Option<PathBuf>,
    skip_gate: bool,
    out: Option<PathBuf>,
    in_place: bool,
    dry_run: bool,
}

fn usage() -> ! {
    eprintln!(
        "moth-patcher — inject the Moth loader and open the Phoenix access gate\n\n\
         USAGE:\n  \
           moth-patcher --app <Payload/Discord.app> [options]\n  \
           moth-patcher --executable <bin> --fatclient <bin> [options]\n\n\
         OPTIONS:\n  \
           --app <dir>         extracted .app (defaults: executable `Discord`, PhoenixFatClient)\n  \
           --executable <f>    path to the main Mach-O (overrides --app default)\n  \
           --fatclient <f>     path to PhoenixFatClient (overrides --app default)\n  \
           --build <id>        Phoenix build id for the gate locator [default: 124398]\n  \
           --dylib-name <s>    weak dylib install name [default: {DEFAULT_DYLIB_NAME}]\n  \
           --dylib-file <f>    built libmoth.dylib to place in <app>/Frameworks/ (needs --app)\n  \
           --skip-gate         don't patch the access gate (for an account that already has access)\n  \
           --out <file.ipa>    package the patched <app> into an unsigned .ipa (implies --in-place)\n  \
           --in-place          overwrite the binaries (default: write <path>.patched)\n  \
           --dry-run           report what would change, write nothing\n  \
           -h, --help          this help"
    );
    std::process::exit(2);
}

fn parse_args() -> Args {
    let mut a = Args {
        app: None,
        executable: None,
        fatclient: None,
        build: "124398".to_string(),
        dylib_name: DEFAULT_DYLIB_NAME.to_string(),
        dylib_file: None,
        skip_gate: false,
        out: None,
        in_place: false,
        dry_run: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = || it.next().unwrap_or_else(|| usage());
        match arg.as_str() {
            "--app" => a.app = Some(PathBuf::from(val())),
            "--executable" => a.executable = Some(PathBuf::from(val())),
            "--fatclient" => a.fatclient = Some(PathBuf::from(val())),
            "--build" => a.build = val(),
            "--dylib-name" => a.dylib_name = val(),
            "--dylib-file" => a.dylib_file = Some(PathBuf::from(val())),
            "--skip-gate" => a.skip_gate = true,
            "--out" => a.out = Some(PathBuf::from(val())),
            "--in-place" => a.in_place = true,
            "--dry-run" => a.dry_run = true,
            "-h" | "--help" => usage(),
            other => {
                eprintln!("unknown argument: {other}\n");
                usage();
            }
        }
    }
    a
}

fn resolve_paths(a: &Args) -> Result<(PathBuf, PathBuf)> {
    if let (Some(e), Some(f)) = (&a.executable, &a.fatclient) {
        return Ok((e.clone(), f.clone()));
    }
    let app = a
        .app
        .as_ref()
        .context("need either --app, or both --executable and --fatclient")?;
    let exe = a
        .executable
        .clone()
        .unwrap_or_else(|| app.join(DEFAULT_EXECUTABLE));
    let fat = a
        .fatclient
        .clone()
        .unwrap_or_else(|| app.join(FATCLIENT_REL));
    Ok((exe, fat))
}

fn output_path(src: &Path, in_place: bool) -> PathBuf {
    if in_place {
        src.to_path_buf()
    } else {
        let mut s = src.as_os_str().to_owned();
        s.push(".patched");
        PathBuf::from(s)
    }
}

fn main() -> Result<()> {
    let mut args = parse_args();
    // Packaging zips the app bundle, so the patched binaries must live inside it.
    if args.out.is_some() {
        args.in_place = true;
    }
    let (exe_path, fat_path) = resolve_paths(&args)?;

    println!("moth-patcher: build {}", args.build);
    println!("  executable : {}", exe_path.display());
    println!("  fatclient  : {}", fat_path.display());
    println!("  dylib      : {}", args.dylib_name);
    if args.dry_run {
        println!("  (dry run — nothing will be written)");
    }
    println!();

    // 1. Inject the loader into the main executable.
    let exe = fs::read(&exe_path).with_context(|| format!("reading {}", exe_path.display()))?;
    let exe_patched = moth_macho::inject_weak_dylib(&exe, &args.dylib_name)
        .context("injecting weak load command")?;
    let before = moth_macho::parse(&exe)?;
    let after = moth_macho::parse(&exe_patched)?;
    println!(
        "[1/2] loader injection: {} load commands -> {} (added weak {})",
        before.ncmds, after.ncmds, args.dylib_name
    );

    // 2. Open the Phoenix access gate in PhoenixFatClient — unless skipped or
    //    the build is unknown (never guess at offsets).
    let fat = fs::read(&fat_path).with_context(|| format!("reading {}", fat_path.display()))?;
    let fat_patched = match gate::plan_gate(&args.build, args.skip_gate) {
        gate::GatePlan::Patch(locator) => {
            let (patched, report) =
                gate::apply(&fat, locator.as_ref()).context("patching Phoenix access gate")?;
            println!("[2/2] access gate ({} locator):", locator.label());
            for (site, outcome) in &report {
                println!("        site {site:#010x}: {outcome:?}");
            }
            patched
        }
        gate::GatePlan::Skip(reason) => {
            println!("[2/2] access gate: skipped ({reason}) — PhoenixFatClient left unchanged");
            fat.clone()
        }
        gate::GatePlan::Unknown(build) => {
            anyhow::bail!(
                "no gate locator for build {build}. If this account already has \
                 Phoenix access (a sideloaded or TestFlight build on an enabled \
                 account), re-run with --skip-gate. Deriving the gate offsets for a \
                 new build is on-device signature work — Moth will not guess at \
                 which bytes to patch."
            );
        }
    };
    let gate_touched = fat_patched != fat;

    if args.dry_run {
        if let Some(df) = &args.dylib_file {
            println!(
                "[+] would place {} -> <app>/Frameworks/libmoth.dylib",
                df.display()
            );
        }
        if let Some(out) = &args.out {
            println!("[+] would package <app> -> {}", out.display());
        }
        println!("\nDry run complete. No files written.");
        return Ok(());
    }

    let exe_out = output_path(&exe_path, args.in_place);
    fs::write(&exe_out, &exe_patched).with_context(|| format!("writing {}", exe_out.display()))?;
    let mut wrote = vec![exe_out.display().to_string()];
    // Only write PhoenixFatClient back if the gate patch actually changed it.
    if gate_touched {
        let fat_out = output_path(&fat_path, args.in_place);
        fs::write(&fat_out, &fat_patched)
            .with_context(|| format!("writing {}", fat_out.display()))?;
        wrote.push(fat_out.display().to_string());
    }

    // 3. Place the built loader dylib into the app bundle's Frameworks/ so the
    //    weak load command resolves. Requires --app (to know Frameworks/).
    if let Some(dylib_src) = &args.dylib_file {
        let app = args
            .app
            .as_ref()
            .context("--dylib-file needs --app (to find <app>/Frameworks/)")?;
        let frameworks = app.join("Frameworks");
        fs::create_dir_all(&frameworks)
            .with_context(|| format!("creating {}", frameworks.display()))?;
        let dylib_dst = frameworks.join("libmoth.dylib");
        fs::copy(dylib_src, &dylib_dst).with_context(|| {
            format!("copying {} -> {}", dylib_src.display(), dylib_dst.display())
        })?;
        wrote.push(dylib_dst.display().to_string());
    }

    println!("\nWrote:");
    for w in &wrote {
        println!("  {w}");
    }

    if !args.in_place {
        println!(
            "\n(Patched binaries written with a .patched suffix; re-run with --in-place to \
                  overwrite in the bundle.)"
        );
    }

    // 4. Package the patched bundle into an unsigned .ipa (symlinks + perms
    //    preserved), ready to hand to a sideload installer that re-signs.
    if let Some(out) = &args.out {
        let app = args
            .app
            .as_ref()
            .context("--out needs --app (the bundle to package)")?;
        let stats = pkg::package_app(app, out)
            .with_context(|| format!("packaging {} into {}", app.display(), out.display()))?;
        println!(
            "\nPackaged {} ({} files, {} symlinks, {} dirs, {:.1} MiB) -> {}",
            app.display(),
            stats.files,
            stats.symlinks,
            stats.dirs,
            stats.bytes as f64 / (1024.0 * 1024.0),
            out.display()
        );
        println!(
            "\nThe .ipa is UNSIGNED. To install:\n  \
             - hand it to Sideloadly / AltStore (they re-sign on install), or\n  \
             - re-sign it yourself with your identity, then sideload."
        );
    } else {
        println!(
            "\nTo finish (needs your signing identity — not done here):\n  \
             1. place the built libmoth.dylib in <app>/Frameworks/ (--dylib-file --in-place)\n  \
             2. re-run with --out Moth.ipa to produce an unsigned .ipa, or zip Payload/ yourself\n  \
             3. hand the .ipa to Sideloadly / AltStore (they re-sign on install)"
        );
    }
    Ok(())
}
