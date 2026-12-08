//! `moth-catalog` — the plugin catalog backend.
//!
//! A catalog is a directory of installable plugins laid out exactly like the
//! install directory, so SDK build output drops straight in:
//! ```text
//!   <catalog>/<id>/manifest    key = value metadata (id, name, grants, description…)
//!   <catalog>/<id>/plugin.js   the bundle
//! ```
//! This crate lists catalog entries, reports which are installed, and installs
//! an entry by copying its folder into the plugins directory
//! (`Documents/moth/plugins/`). Browsing and the install trigger belong to the
//! native settings UI; this is the data + action layer it calls.
//!
//! It deliberately has no network dependency: a catalog is a directory (shipped
//! in the app, synced, or — later — populated from a remote index). Remote fetch
//! is a separate concern layered on top.

use std::path::Path;

/// One plugin as advertised by the catalog (metadata only; the bundle stays on
/// disk until installed).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub grants: Vec<String>,
    /// True when an entry with this id is already in the plugins directory.
    pub installed: bool,
}

#[derive(thiserror::Error, Debug)]
pub enum CatalogError {
    #[error("catalog has no entry {0:?}")]
    NoSuchEntry(String),
    #[error("entry {id:?} is missing its {file}")]
    Incomplete { id: String, file: &'static str },
    #[error("io error on {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Parse the `key = value` manifest (shared format with the loader; adds the
/// optional `description`). Unknown keys and blank/`#` lines are ignored.
#[must_use]
pub fn parse_entry(id_fallback: &str, text: &str) -> CatalogEntry {
    let mut e = CatalogEntry {
        id: id_fallback.to_owned(),
        ..Default::default()
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "id" if !v.is_empty() => e.id = v.to_owned(),
            "name" => e.name = v.to_owned(),
            "version" => e.version = v.to_owned(),
            "author" => e.author = v.to_owned(),
            "description" => e.description = v.to_owned(),
            "grants" => {
                e.grants = v
                    .split(',')
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            _ => {}
        }
    }
    if e.name.is_empty() {
        e.name = e.id.clone();
    }
    e
}

/// Ids present in the plugins directory (folders with a `manifest`).
#[must_use]
pub fn installed_ids(plugins_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("manifest").is_file())
        .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
        .collect();
    ids.sort();
    ids
}

/// List catalog entries (sorted by id), each flagged with whether it is already
/// installed in `plugins_dir`. A missing catalog directory yields an empty list.
#[must_use]
pub fn list(catalog_dir: &Path, plugins_dir: &Path) -> Vec<CatalogEntry> {
    let installed = installed_ids(plugins_dir);
    let Ok(entries) = std::fs::read_dir(catalog_dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();

    let mut out = Vec::new();
    for dir in dirs {
        let Some(folder) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(dir.join("manifest")) else {
            continue; // not a well-formed catalog entry
        };
        let mut entry = parse_entry(folder, &text);
        entry.installed = installed.contains(&entry.id);
        out.push(entry);
    }
    out
}

/// Install catalog entry `id` by copying its `manifest` and `plugin.js` into
/// `<plugins_dir>/<id>/`. Overwrites an existing install of the same id.
pub fn install(catalog_dir: &Path, id: &str, plugins_dir: &Path) -> Result<(), CatalogError> {
    let src = catalog_dir.join(id);
    if !src.join("manifest").is_file() {
        return Err(CatalogError::NoSuchEntry(id.to_owned()));
    }
    if !src.join("plugin.js").is_file() {
        return Err(CatalogError::Incomplete {
            id: id.to_owned(),
            file: "plugin.js",
        });
    }
    let dst = plugins_dir.join(id);
    std::fs::create_dir_all(&dst).map_err(|source| CatalogError::Io {
        path: dst.display().to_string(),
        source,
    })?;
    for file in ["manifest", "plugin.js"] {
        std::fs::copy(src.join(file), dst.join(file)).map_err(|source| CatalogError::Io {
            path: dst.join(file).display().to_string(),
            source,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mothcat-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn entry(dir: &Path, id: &str, manifest: &str, js: &str) {
        let d = dir.join(id);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("manifest"), manifest).unwrap();
        std::fs::write(d.join("plugin.js"), js).unwrap();
    }

    #[test]
    fn lists_entries_with_metadata_and_installed_flag() {
        let root = tmp();
        let (cat, plugins) = (root.join("catalog"), root.join("plugins"));
        entry(
            &cat,
            "text-replace",
            "id = text-replace\nname = Text Replace\nversion = 0.1.0\nauthor = moth\ndescription = swap text as you send\ngrants = messages\n",
            "var MothPlugin={};",
        );
        entry(
            &cat,
            "silencer",
            "name = Silencer\ngrants = messages\n",
            "x",
        );
        // text-replace is already installed; silencer is not.
        entry(&plugins, "text-replace", "id = text-replace\n", "x");

        let list = list(&cat, &plugins);
        assert_eq!(list.len(), 2);
        let tr = list.iter().find(|e| e.id == "text-replace").unwrap();
        assert_eq!(tr.description, "swap text as you send");
        assert_eq!(tr.grants, vec!["messages"]);
        assert!(tr.installed);
        let si = list.iter().find(|e| e.id == "silencer").unwrap();
        assert_eq!(si.name, "Silencer"); // name defaults to id-less -> folder
        assert!(!si.installed);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn install_copies_entry_and_shows_as_installed() {
        let root = tmp();
        let (cat, plugins) = (root.join("catalog"), root.join("plugins"));
        entry(
            &cat,
            "silencer",
            "id = silencer\ngrants = messages\n",
            "SILENCER_JS",
        );

        assert!(!list(&cat, &plugins)[0].installed);
        install(&cat, "silencer", &plugins).unwrap();
        assert_eq!(
            std::fs::read_to_string(plugins.join("silencer/plugin.js")).unwrap(),
            "SILENCER_JS"
        );
        assert!(list(&cat, &plugins)[0].installed);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn install_errors_on_unknown_or_incomplete() {
        let root = tmp();
        let (cat, plugins) = (root.join("catalog"), root.join("plugins"));
        assert!(matches!(
            install(&cat, "nope", &plugins),
            Err(CatalogError::NoSuchEntry(_))
        ));
        // manifest but no plugin.js
        let d = cat.join("broken");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("manifest"), "id = broken\n").unwrap();
        assert!(matches!(
            install(&cat, "broken", &plugins),
            Err(CatalogError::Incomplete { .. })
        ));
        std::fs::remove_dir_all(&root).ok();
    }
}
