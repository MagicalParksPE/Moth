//! `moth-themes` — colour and font theming for Phoenix.
//!
//! Mobile Phoenix has no DOM, so a theme is not CSS: it is a set of colour-token
//! and font overrides applied by rewriting prop values in the UI-op batches as
//! they cross the bridge (via a `moth-bridge` sink). A theme is described by a
//! small manifest plus a colour map; applied at M5 once the UI-op prop table is
//! known.

use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct ThemeManifest {
    pub name: String,
    pub author: Option<String>,
    pub description: Option<String>,
    /// Semantic colour token -> value (e.g. "BACKGROUND_PRIMARY" -> "#1b1b1f").
    pub colors: BTreeMap<String, String>,
    /// Optional font family overrides: (main, mono).
    pub fonts: Option<(String, String)>,
}

#[derive(thiserror::Error, Debug)]
pub enum ThemeError {
    #[error("invalid colour value for token {0}")]
    BadColor(String),
}

impl ThemeManifest {
    /// Validate colour values look like `#rgb`/`#rrggbb`/`#rrggbbaa`.
    pub fn validate(&self) -> Result<(), ThemeError> {
        for (tok, v) in &self.colors {
            let hex = v.strip_prefix('#').unwrap_or(v);
            let ok = matches!(hex.len(), 3 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
            if !ok {
                return Err(ThemeError::BadColor(tok.clone()));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_colors() {
        let mut t = ThemeManifest {
            name: "t".into(),
            ..Default::default()
        };
        t.colors.insert("BG".into(), "#1b1b1f".into());
        assert!(t.validate().is_ok());
        t.colors.insert("BAD".into(), "nope".into());
        assert!(t.validate().is_err());
    }
}
