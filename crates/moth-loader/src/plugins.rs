//! Load user plugins from disk at launch.
//!
//! Layout (under the app's Documents directory):
//! ```text
//!   Documents/moth/plugins/<id>/manifest    key = value metadata (grants here)
//!   Documents/moth/plugins/<id>/plugin.js   the esbuild IIFE bundle
//! ```
//!
//! Security: a plugin's **grants come from the manifest, never the JS**. The JS
//! cannot widen its own capabilities — the manifest (written by the user or a
//! catalog they trust) is the sole source, and the runtime enforces it at the
//! API boundary. The manifest is a simple `key = value` format on purpose, so
//! the injected dylib needs no JSON/TOML parser.

use std::path::Path;

use moth_api::{Capability, Grants};
use moth_runtime::Plugin;

/// Result of scanning the plugins directory: the plugins that loaded, and
/// human-readable notes about anything skipped (logged, never fatal).
#[derive(Debug, Default)]
pub struct LoadReport {
    pub loaded: Vec<Plugin>,
    pub errors: Vec<String>,
}

#[derive(Default)]
struct Manifest {
    id: String,
    name: String,
    version: String,
    author: String,
    grants: Vec<String>,
}

/// Parse the `key = value` manifest. Unknown keys and blank/`#` lines are
/// ignored; `grants` is a comma-separated list.
fn parse_manifest(text: &str) -> Manifest {
    let mut m = Manifest::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let (key, val) = (key.trim(), val.trim());
        match key {
            "id" => m.id = val.to_owned(),
            "name" => m.name = val.to_owned(),
            "version" => m.version = val.to_owned(),
            "author" => m.author = val.to_owned(),
            "grants" => {
                m.grants = val
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            _ => {}
        }
    }
    m
}

/// Scan `plugins_dir` for `<id>/{manifest,plugin.js}` plugin folders. A missing
/// directory is not an error (returns empty); malformed entries are skipped with
/// a note. Folders are processed in sorted order for determinism.
#[must_use]
pub fn load_plugins_from(plugins_dir: &Path) -> LoadReport {
    let mut report = LoadReport::default();
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return report; // no plugins dir yet — nothing to load
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    for pdir in dirs {
        let folder = pdir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_owned();
        let Ok(manifest_text) = std::fs::read_to_string(pdir.join("manifest")) else {
            report
                .errors
                .push(format!("{folder}: no manifest, skipped"));
            continue;
        };
        let Ok(source) = std::fs::read_to_string(pdir.join("plugin.js")) else {
            report
                .errors
                .push(format!("{folder}: no plugin.js, skipped"));
            continue;
        };
        let m = parse_manifest(&manifest_text);
        let id = if m.id.is_empty() {
            folder.clone()
        } else {
            m.id
        };

        let mut grants = Grants::new();
        for g in &m.grants {
            match Capability::from_id(g) {
                Some(c) => grants.grant(c),
                None => report
                    .errors
                    .push(format!("{id}: unknown grant {g:?} (ignored)")),
            }
        }

        report.loaded.push(Plugin {
            name: if m.name.is_empty() {
                id.clone()
            } else {
                m.name
            },
            version: if m.version.is_empty() {
                "0.0.0".to_owned()
            } else {
                m.version
            },
            author: if m.author.is_empty() {
                "unknown".to_owned()
            } else {
                m.author
            },
            grants,
            source,
            enabled: true,
            id,
        });
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_plugin(root: &Path, folder: &str, manifest: &str, js: &str) {
        let d = root.join(folder);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("manifest"), manifest).unwrap();
        std::fs::write(d.join("plugin.js"), js).unwrap();
    }

    fn tmp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mothplugins-{}-{}",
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
    fn loads_a_plugin_with_manifest_grants() {
        let root = tmp();
        write_plugin(
            &root,
            "text-replace",
            "id = text-replace\nname = Text Replace\nversion = 1.2.3\nauthor = me\ngrants = messages, rewrite\n",
            "var MothPlugin = {};",
        );
        let r = load_plugins_from(&root);
        assert_eq!(r.errors, Vec::<String>::new(), "{r:?}");
        assert_eq!(r.loaded.len(), 1);
        let p = &r.loaded[0];
        assert_eq!(p.id, "text-replace");
        assert_eq!(p.name, "Text Replace");
        assert_eq!(p.version, "1.2.3");
        assert!(p.grants.has(Capability::Messages));
        assert!(p.grants.has(Capability::Rewrite));
        assert!(!p.grants.has(Capability::Http));
        assert_eq!(p.source, "var MothPlugin = {};");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn unknown_grant_is_ignored_with_a_note() {
        let root = tmp();
        write_plugin(&root, "p", "grants = messages, bogus\n", "x");
        let r = load_plugins_from(&root);
        assert_eq!(r.loaded.len(), 1);
        assert!(r.loaded[0].grants.has(Capability::Messages));
        assert!(
            r.errors.iter().any(|e| e.contains("unknown grant")),
            "{r:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_manifest_is_skipped() {
        let root = tmp();
        let d = root.join("broken");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("plugin.js"), "x").unwrap();
        let r = load_plugins_from(&root);
        assert!(r.loaded.is_empty());
        assert!(r.errors.iter().any(|e| e.contains("no manifest")), "{r:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missing_dir_is_empty_not_an_error() {
        let r = load_plugins_from(Path::new("/no/such/moth/plugins"));
        assert!(r.loaded.is_empty() && r.errors.is_empty());
    }

    #[test]
    fn id_defaults_to_folder_name() {
        let root = tmp();
        write_plugin(&root, "fallback-id", "name = No Id Here\n", "x");
        let r = load_plugins_from(&root);
        assert_eq!(r.loaded[0].id, "fallback-id");
        std::fs::remove_dir_all(&root).ok();
    }
}
