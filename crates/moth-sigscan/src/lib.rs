//! `moth-sigscan` — byte-pattern scanning with wildcards.
//!
//! Used two ways: at patch time over a Mach-O image on disk, and at runtime
//! over a loaded image, to find code whose absolute offset moves between
//! Phoenix builds. Keeping locators as signatures (not hardcoded offsets) is
//! how Moth stays alive across the alpha's churn.
//!
//! A [`Pattern`] is a sequence of [`Nibble`]s, each either a fixed byte or a
//! wildcard (`??`). Parse one from the usual IDA-style string, e.g.
//! `"08 9d 90 52 ?? ?? 08 8b"`.

use std::fmt;

#[derive(thiserror::Error, Debug)]
pub enum PatternError {
    #[error("empty pattern")]
    Empty,
    #[error("bad token {0:?} (want two hex digits or `??`)")]
    BadToken(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Byte {
    Fixed(u8),
    Any,
}

#[derive(Clone)]
pub struct Pattern(pub Vec<Byte>);

impl Pattern {
    /// Parse `"08 9d ?? 52"` (whitespace-separated, `??`/`?`/`*` = wildcard).
    pub fn parse(s: &str) -> Result<Self, PatternError> {
        let mut out = Vec::new();
        for tok in s.split_whitespace() {
            match tok {
                "??" | "?" | "*" => out.push(Byte::Any),
                _ => {
                    let v = u8::from_str_radix(tok, 16)
                        .map_err(|_| PatternError::BadToken(tok.to_owned()))?;
                    out.push(Byte::Fixed(v));
                }
            }
        }
        if out.is_empty() {
            return Err(PatternError::Empty);
        }
        Ok(Pattern(out))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[must_use]
    pub fn matches_at(&self, hay: &[u8], at: usize) -> bool {
        if at + self.0.len() > hay.len() {
            return false;
        }
        self.0.iter().enumerate().all(|(i, b)| match b {
            Byte::Any => true,
            Byte::Fixed(v) => hay[at + i] == *v,
        })
    }

    /// Every offset in `hay` where the pattern matches.
    #[must_use]
    pub fn find_all(&self, hay: &[u8]) -> Vec<usize> {
        if self.0.is_empty() || hay.len() < self.0.len() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for at in 0..=hay.len() - self.0.len() {
            if self.matches_at(hay, at) {
                hits.push(at);
            }
        }
        hits
    }

    /// Expect exactly `n` matches; useful when a signature is meant to be
    /// unique (or to hit a known fixed count, like the two gate evaluators).
    pub fn find_exactly(&self, hay: &[u8], n: usize) -> Result<Vec<usize>, Vec<usize>> {
        let hits = self.find_all(hay);
        if hits.len() == n {
            Ok(hits)
        } else {
            Err(hits)
        }
    }
}

impl fmt::Debug for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, b) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, " ")?;
            }
            match b {
                Byte::Any => write!(f, "??")?,
                Byte::Fixed(v) => write!(f, "{v:02x}")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_and_counts() {
        let hay = [0x08, 0x9d, 0x90, 0x52, 0xaa, 0xbb, 0x08, 0x9d, 0x99, 0x52];
        let p = Pattern::parse("08 9d ?? 52").unwrap();
        assert_eq!(p.find_all(&hay), vec![0, 6]);
        assert!(p.find_exactly(&hay, 2).is_ok());
        assert!(p.find_exactly(&hay, 1).is_err());
    }

    #[test]
    fn rejects_bad() {
        assert!(Pattern::parse("zz").is_err());
        assert!(Pattern::parse("").is_err());
    }
}
