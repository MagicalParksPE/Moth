//! Package an extracted, patched `.app` back into an (unsigned) `.ipa`.
//!
//! An `.ipa` is a zip with the app under `Payload/<App>.app/…`. Getting this
//! right means **preserving bundle fidelity**: iOS bundles rely on symlinks
//! (e.g. inside `.framework`s) and on the executable bit of the main binary,
//! dylibs and framework binaries. A naive "zip the folder" that dereferences
//! symlinks or drops permissions yields a bundle that won't re-sign or launch.
//!
//! The result is left **unsigned** on purpose: signing needs the user's
//! identity, and sideload installers (AltStore / Sideloadly) re-sign on install.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// What went into the archive.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PackStats {
    pub files: usize,
    pub symlinks: usize,
    pub dirs: usize,
    pub bytes: u64,
}

/// Package `app_dir` (an extracted `<Name>.app`) into an unsigned `.ipa` at
/// `out`, laid out as `Payload/<Name>.app/…`, preserving symlinks and unix
/// permissions. Overwrites `out` if it exists.
pub fn package_app(app_dir: &Path, out: &Path) -> Result<PackStats> {
    let app_name = app_dir
        .file_name()
        .and_then(|s| s.to_str())
        .context("app path has no final component")?;
    let file = fs::File::create(out).with_context(|| format!("creating {}", out.display()))?;
    let mut zip = ZipWriter::new(io::BufWriter::new(file));
    let mut stats = PackStats::default();

    zip.add_directory("Payload/", dir_opts(0o755))
        .context("writing Payload/ entry")?;
    stats.dirs += 1;

    add_tree(
        &mut zip,
        app_dir,
        &format!("Payload/{app_name}"),
        &mut stats,
    )?;
    zip.finish().context("finalizing .ipa")?;
    Ok(stats)
}

fn dir_opts(mode: u32) -> SimpleFileOptions {
    SimpleFileOptions::default().unix_permissions(mode)
}

/// Recursively add `dir` to the archive under `arc_dir`, preserving symlinks,
/// permissions and (deterministically ordered) structure.
fn add_tree(
    zip: &mut ZipWriter<io::BufWriter<fs::File>>,
    dir: &Path,
    arc_dir: &str,
    stats: &mut PackStats,
) -> Result<()> {
    let dir_md = fs::symlink_metadata(dir).with_context(|| format!("stat {}", dir.display()))?;
    zip.add_directory(
        format!("{arc_dir}/"),
        dir_opts(dir_md.permissions().mode() & 0o7777),
    )
    .with_context(|| format!("writing dir entry {arc_dir}/"))?;
    stats.dirs += 1;

    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<io::Result<_>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_str().context("non-UTF-8 file name in bundle")?;
        let arc = format!("{arc_dir}/{name}");
        let md = fs::symlink_metadata(&path).with_context(|| format!("stat {}", path.display()))?;
        let mode = md.permissions().mode() & 0o7777;

        if md.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let target = target
                .to_str()
                .context("non-UTF-8 symlink target in bundle")?;
            zip.add_symlink(arc, target, dir_opts(mode))
                .with_context(|| format!("writing symlink {}", path.display()))?;
            stats.symlinks += 1;
        } else if md.is_dir() {
            add_tree(zip, &path, &arc, stats)?;
        } else {
            let opts = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(mode);
            zip.start_file(arc, opts)
                .with_context(|| format!("starting file {}", path.display()))?;
            let mut f =
                fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?;
            let n = io::copy(&mut f, zip).with_context(|| format!("writing {}", path.display()))?;
            stats.files += 1;
            stats.bytes += n;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn packages_with_symlinks_and_perms_preserved() {
        let tmp = std::env::temp_dir().join(format!("mothpkg-{}", std::process::id()));
        let app = tmp.join("Test.app");
        let fw = app.join("Frameworks");
        fs::create_dir_all(&fw).unwrap();
        // A regular file.
        fs::write(app.join("Info.plist"), b"<plist/>").unwrap();
        // An executable (main binary).
        let exe = app.join("Test");
        fs::write(&exe, b"\xcf\xfa\xed\xfe binary").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        // A dylib + a symlink pointing at it (framework idiom).
        fs::write(fw.join("libmoth.dylib"), b"dylib").unwrap();
        symlink("libmoth.dylib", fw.join("libmoth.link.dylib")).unwrap();

        let out = tmp.join("Test.ipa");
        let stats = package_app(&app, &out).unwrap();
        assert_eq!(stats.symlinks, 1, "{stats:?}");
        assert!(stats.files >= 3, "{stats:?}");

        // Read the archive back and check fidelity.
        let mut zr = zip::ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
        let names: Vec<String> = (0..zr.len())
            .map(|i| zr.by_index(i).unwrap().name().to_owned())
            .collect();
        assert!(
            names.iter().any(|n| n == "Payload/Test.app/Info.plist"),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n == "Payload/Test.app/Frameworks/"),
            "{names:?}"
        );

        // Executable bit preserved on the main binary.
        let exe_entry = zr.by_name("Payload/Test.app/Test").unwrap();
        assert_eq!(
            exe_entry.unix_mode().unwrap() & 0o111,
            0o111,
            "exec bit lost"
        );
        drop(exe_entry);

        // Symlink preserved as a symlink pointing at the right target.
        let mut link = zr
            .by_name("Payload/Test.app/Frameworks/libmoth.link.dylib")
            .unwrap();
        assert!(link.is_symlink(), "entry is not a symlink");
        let mut target = String::new();
        io::Read::read_to_string(&mut link, &mut target).unwrap();
        assert_eq!(target, "libmoth.dylib");
        drop(link);

        fs::remove_dir_all(&tmp).ok();
    }
}
