//! `moth-recon` — read-only reconnaissance of the loaded Phoenix image.
//!
//! Portable: [`analyze`] takes the raw bytes of a mapped Mach-O image and
//! reports what a human (or future locator) needs to find the bridge — segment
//! ranges, linked dylibs, and where candidate code signatures occur. The iOS
//! layer (in `moth-loader`) forms a slice over the live `__TEXT` of
//! `PhoenixFatClient` and calls this; nothing here reads process memory, so it
//! is fully testable on the host against the real binary.

use moth_macho::Segment;
use moth_sigscan::Pattern;

/// Access-gate evaluator entry prologue — **357.0 / build 124398 only**. It has
/// a baked-in immediate and gets **0 matches on 358.0**, so do not rely on it
/// cross-build (see `docs/builds.md`). Even on 357 it is not unique (a common
/// field-load idiom), so recon reports *all* matches; the two gate sites are
/// picked out from them. A durable locator must anchor on build-stable
/// structure, not a prologue like this.
pub const GATE_PROLOGUE: &str = "08 9d 90 52 08 00 08 8b";

/// Result of analysing an image. `render` turns it into log lines.
pub struct ReconReport {
    pub magic_ok: bool,
    pub ncmds: u32,
    pub image_len: usize,
    pub segments: Vec<Segment>,
    pub dylibs: Vec<String>,
    /// (label, offsets) for each scanned signature.
    pub hits: Vec<(String, Vec<usize>)>,
}

impl ReconReport {
    /// Human-readable lines for the on-device viewer.
    #[must_use]
    pub fn render(&self) -> Vec<String> {
        let mut out = Vec::new();
        out.push(format!(
            "image: {} bytes, magic_ok={}, ncmds={}",
            self.image_len, self.magic_ok, self.ncmds
        ));
        for s in &self.segments {
            out.push(format!(
                "  seg {:<12} vm=0x{:x} size=0x{:x} file=0x{:x}:0x{:x}",
                s.name, s.vmaddr, s.vmsize, s.fileoff, s.filesize
            ));
        }
        if !self.dylibs.is_empty() {
            let shown: Vec<&str> = self.dylibs.iter().take(8).map(String::as_str).collect();
            out.push(format!(
                "  dylibs ({}): {}{}",
                self.dylibs.len(),
                shown.join(", "),
                if self.dylibs.len() > shown.len() {
                    ", …"
                } else {
                    ""
                }
            ));
        }
        for (label, offs) in &self.hits {
            let preview: Vec<String> = offs.iter().take(8).map(|o| format!("0x{o:x}")).collect();
            out.push(format!(
                "  sig {label}: {} hit(s){}{}",
                offs.len(),
                if offs.is_empty() { "" } else { " @ " },
                preview.join(", ")
            ));
        }
        out
    }
}

/// Analyse an image, scanning the built-in gate prologue only.
#[must_use]
pub fn analyze(image: &[u8]) -> ReconReport {
    analyze_with(image, &[("gate-prologue", GATE_PROLOGUE)])
}

/// Analyse an image, scanning each `(label, pattern)` (IDA-style, wildcards ok).
/// A malformed pattern is reported as zero hits rather than failing the run.
#[must_use]
pub fn analyze_with(image: &[u8], patterns: &[(&str, &str)]) -> ReconReport {
    let parsed = moth_macho::parse(image).ok();
    let hits = patterns
        .iter()
        .map(|(label, pat)| {
            let offs = Pattern::parse(pat)
                .map(|p| p.find_all(image))
                .unwrap_or_default();
            ((*label).to_string(), offs)
        })
        .collect();

    ReconReport {
        magic_ok: parsed.is_some(),
        ncmds: parsed.as_ref().map_or(0, |m| m.ncmds),
        image_len: image.len(),
        segments: parsed
            .as_ref()
            .map(|m| m.segments.clone())
            .unwrap_or_default(),
        dylibs: parsed
            .map(|m| m.dylibs.into_iter().map(|d| d.name).collect())
            .unwrap_or_default(),
        hits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_patterns_without_valid_macho() {
        // Not a Mach-O, but the signature scan still runs.
        let mut buf = vec![0u8; 256];
        let sig = [0x08, 0x9d, 0x90, 0x52, 0x08, 0x00, 0x08, 0x8b];
        buf[64..72].copy_from_slice(&sig);
        buf[200..208].copy_from_slice(&sig);
        let r = analyze(&buf);
        assert!(!r.magic_ok);
        assert_eq!(r.hits[0].1, vec![64, 200]);
        assert!(r
            .render()
            .iter()
            .any(|l| l.contains("gate-prologue: 2 hit")));
    }

    #[test]
    fn real_binary() {
        // Validate against the real PhoenixFatClient when provided:
        //   MOTH_PHOENIX_FATCLIENT=/path/to/PhoenixFatClient cargo test -p moth-recon
        let Ok(path) = std::env::var("MOTH_PHOENIX_FATCLIENT") else {
            eprintln!("skip: set MOTH_PHOENIX_FATCLIENT");
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let r = analyze(&bytes);
        assert!(r.magic_ok);
        assert!(r.segments.iter().any(|s| s.name == "__TEXT"));
        assert!(!r.dylibs.is_empty());
        let gate = &r.hits[0].1;
        assert!(
            gate.len() >= 2,
            "expected >=2 prologue hits, got {}",
            gate.len()
        );
        assert!(
            gate.contains(&0x1bc_4c94) && gate.contains(&0x1bc_4ce4),
            "known gate sites present"
        );
        for line in r.render() {
            eprintln!("{line}");
        }
    }
}
