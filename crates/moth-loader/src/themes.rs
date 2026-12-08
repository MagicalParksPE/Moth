//! Load colour themes from disk at launch.
//!
//! Layout (under the app's Documents directory):
//! ```text
//!   Documents/moth/themes/<id>/colors     `from = to` ARGB colour remaps
//!   Documents/moth/themes/<id>/manifest   (optional) name/author metadata
//! ```
//!
//! A theme is applied by remapping colour values in the UI-op batches as they
//! cross the bridge (a [`ThemeSink`](moth_bridge::ThemeSink)). All theme folders
//! found are merged into one set of remaps — one active theme is the common
//! case, but overlapping remaps simply union (later entries win on a clash).

use std::path::Path;

/// Merged remaps to apply, plus human-readable notes about anything skipped.
#[derive(Debug, Default)]
pub struct ThemeLoad {
    pub remaps: Vec<(u32, u32)>,
    pub notes: Vec<String>,
}

/// Scan `themes_dir` for `<id>/colors` files and merge their remaps. A missing
/// directory is not an error (returns empty). Folders are processed sorted.
#[must_use]
pub fn load_themes_from(themes_dir: &Path) -> ThemeLoad {
    let mut out = ThemeLoad::default();
    let Ok(entries) = std::fs::read_dir(themes_dir) else {
        return out;
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for tdir in dirs {
        let id = tdir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_owned();
        let Ok(text) = std::fs::read_to_string(tdir.join("colors")) else {
            out.notes.push(format!("{id}: no colors file, skipped"));
            continue;
        };
        let (remaps, errors) = moth_themes::parse_color_remaps(&text);
        for e in errors {
            out.notes.push(format!("{id}: {e}"));
        }
        out.notes.push(format!("{id}: {} remap(s)", remaps.len()));
        out.remaps
            .extend(remaps.into_iter().map(|r| (r.from, r.to)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "moththemes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn loads_and_merges_theme_colors() {
        let root = tmp();
        let d = root.join("violet");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("colors"), "ff5865f2 = ff8a2be2\n5865f2 = 8a2be2\n").unwrap();
        let load = load_themes_from(&root);
        assert_eq!(
            load.remaps,
            vec![(0xff58_65f2, 0xff8a_2be2), (0xff58_65f2, 0xff8a_2be2)]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_colors_is_skipped_missing_dir_is_empty() {
        let root = tmp();
        std::fs::create_dir_all(root.join("broken")).unwrap();
        let load = load_themes_from(&root);
        assert!(load.remaps.is_empty());
        assert!(load.notes.iter().any(|n| n.contains("no colors file")));
        std::fs::remove_dir_all(&root).ok();

        let empty = load_themes_from(Path::new("/no/such/moth/themes"));
        assert!(empty.remaps.is_empty() && empty.notes.is_empty());
    }
}
