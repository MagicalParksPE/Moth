//! `moth-themes` — colour and font theming for Phoenix.
//!
//! Mobile Phoenix has no DOM, so a theme is not CSS: it is a set of colour-token
//! and font overrides applied by rewriting prop values in the UI-op batches as
//! they cross the bridge (via a `moth-bridge` sink). A theme is described by a
//! small manifest plus a colour map; applied at M5 once the UI-op prop table is
//! known.

use std::collections::BTreeMap;

/// A single colour substitution applied to UI-op prop values: wherever the
/// packed ARGB `from` appears as a colour, it is rewritten to `to`. This is the
/// form a theme takes *today* — value remapping needs no semantic prop-table
/// knowledge, unlike [`ThemeManifest`]'s token map (which maps to remaps once
/// the on-device colour-prop table is known).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRemap {
    /// Packed ARGB to match (alpha in the high byte, e.g. `0xff5865f2`).
    pub from: u32,
    /// Packed ARGB to substitute.
    pub to: u32,
}

/// Parse `from = to` colour-remap lines (blank lines and `#` comments ignored).
/// Each side is hex ARGB/RGB, `#` optional: 6 digits are treated as opaque
/// (`0xff` alpha), 8 digits carry their own alpha. Returns the valid remaps and
/// a note per malformed line.
#[must_use]
pub fn parse_color_remaps(text: &str) -> (Vec<ColorRemap>, Vec<String>) {
    let mut remaps = Vec::new();
    let mut errors = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((l, r)) = line.split_once('=') else {
            errors.push(format!("line {}: no '='", lineno + 1));
            continue;
        };
        match (parse_argb(l.trim()), parse_argb(r.trim())) {
            (Some(from), Some(to)) => remaps.push(ColorRemap { from, to }),
            _ => errors.push(format!("line {}: bad colour", lineno + 1)),
        }
    }
    (remaps, errors)
}

/// Parse an ARGB/RGB hex colour (`#` optional). 6 digits → opaque `0xff` alpha;
/// 8 digits → as given. `None` on anything else.
#[must_use]
pub fn parse_argb(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16)
            .ok()
            .map(|rgb| 0xff00_0000 | rgb),
        8 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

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

    #[test]
    fn parses_argb_rgb_and_alpha() {
        assert_eq!(parse_argb("#5865f2"), Some(0xff58_65f2)); // 6 -> opaque
        assert_eq!(parse_argb("805865f2"), Some(0x8058_65f2)); // 8 -> as given
        assert_eq!(parse_argb("nope"), None);
        assert_eq!(parse_argb("12345"), None);
    }

    #[test]
    fn parses_color_remaps_and_reports_bad_lines() {
        let (remaps, errors) = parse_color_remaps(
            "# blurple -> violet\nff5865f2 = ff8a2be2\n#comment\n5865f2=8a2be2\nbad line\n",
        );
        assert_eq!(
            remaps,
            vec![
                ColorRemap {
                    from: 0xff58_65f2,
                    to: 0xff8a_2be2
                },
                ColorRemap {
                    from: 0xff58_65f2,
                    to: 0xff8a_2be2
                },
            ]
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
    }
}
