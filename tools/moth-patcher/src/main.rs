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
use moth_patcher::gate;

const DEFAULT_DYLIB_NAME: &str = "@executable_path/Frameworks/libmoth.dylib";
const DEFAULT_EXECUTABLE: &str = "Discord";
const FATCLIENT_REL: &str = "Frameworks/PhoenixFatClient.framework/PhoenixFatClient";

struct Args {
    app: Option<PathBuf>,
    executable: Option<PathBuf>,
    fatclient: Option<PathBuf>,
    build: String,
    dylib_name: String,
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
    let args = parse_args();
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

    // 2. Open the Phoenix access gate in PhoenixFatClient.
    let fat = fs::read(&fat_path).with_context(|| format!("reading {}", fat_path.display()))?;
    let locator = gate::locator_for_build(&args.build)
        .with_context(|| format!("no gate locator for build {}", args.build))?;
    let (fat_patched, report) =
        gate::apply(&fat, locator.as_ref()).context("patching Phoenix access gate")?;
    println!("[2/2] access gate ({} locator):", locator.label());
    for (site, outcome) in &report {
        println!("        site {site:#010x}: {outcome:?}");
    }

    if args.dry_run {
        println!("\nDry run complete. No files written.");
        return Ok(());
    }

    let exe_out = output_path(&exe_path, args.in_place);
    let fat_out = output_path(&fat_path, args.in_place);
    fs::write(&exe_out, &exe_patched).with_context(|| format!("writing {}", exe_out.display()))?;
    fs::write(&fat_out, &fat_patched).with_context(|| format!("writing {}", fat_out.display()))?;
    println!("\nWrote:\n  {}\n  {}", exe_out.display(), fat_out.display());

    println!(
        "\nRemaining steps to a runnable app (not done by this tool yet):\n  \
         - drop the built `libmoth.dylib` into <app>/Frameworks/\n  \
         - add the Moth plugin manifest file\n  \
         - re-sign the app and zip Payload/ back into an .ipa\n  \
         - sideload (AltStore / Sideloadly)"
    );
    if !args.in_place {
        println!("\n(Patched copies written with a .patched suffix; re-run with --in-place to overwrite.)");
    }
    Ok(())
}
