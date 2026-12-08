//! The Phoenix access gate.
//!
//! Phoenix is gated to Discord's test group by a pair of evaluator functions
//! in `PhoenixFatClient`. Forcing each to return true lets any account open
//! Phoenix. Each evaluator is patched at its entry with an arm64 stub:
//!
//! ```text
//!   mov w0, #1    ; 20 00 80 52
//!   ret           ; c0 03 5f d6
//! ```
//!
//! Locating the two evaluators robustly across builds is signature work that
//! must be validated against a running app (milestone M2); see
//! [`SignatureLocator`]. Until then, [`KnownOffsets`] carries file offsets
//! validated for a specific build and **verifies the stock prologue before
//! writing**, so it can never patch the wrong bytes.

use moth_sigscan::Pattern;

/// The 8-byte entry prologue shared by the stock evaluators (build 124398).
/// Not unique on its own (it is a common field-load idiom), which is exactly
/// why a bare signature scan is insufficient and offsets are verified.
pub const STOCK_PROLOGUE: [u8; 8] = [0x08, 0x9d, 0x90, 0x52, 0x08, 0x00, 0x08, 0x8b];

/// `mov w0, #1 ; ret` — the evaluator always returns true once patched.
pub const STUB_RETURN_TRUE: [u8; 8] = [0x20, 0x00, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6];

/// How many evaluators the gate has (both must be patched).
pub const EVALUATOR_COUNT: usize = 2;

#[derive(Debug, PartialEq, Eq)]
pub enum SiteOutcome {
    Patched,
    AlreadyPatched,
}

/// Patched image bytes plus the per-site outcome report.
pub type PatchOutcome = (Vec<u8>, Vec<(usize, SiteOutcome)>);

#[derive(thiserror::Error, Debug)]
pub enum GateError {
    #[error("no gate locator registered for build {0:?}")]
    UnknownBuild(String),
    #[error("expected {EVALUATOR_COUNT} evaluator sites, locator produced {0}")]
    WrongSiteCount(usize),
    #[error("unexpected bytes at gate site {site:#x}: found {found:02x?} (neither the stock prologue nor the patched stub)")]
    UnexpectedBytes { site: usize, found: [u8; 8] },
    #[error("site {0:#x} runs past the end of the image")]
    OutOfBounds(usize),
}

/// Something that can find the gate evaluator entry offsets in an image.
pub trait GateLocator {
    fn locate(&self, image: &[u8]) -> Result<Vec<usize>, GateError>;
    fn label(&self) -> &str;
}

/// File offsets validated for one specific build, patched only after the
/// stock prologue is confirmed present.
pub struct KnownOffsets {
    pub build: &'static str,
    pub offsets: &'static [usize],
}

impl GateLocator for KnownOffsets {
    fn locate(&self, image: &[u8]) -> Result<Vec<usize>, GateError> {
        for &o in self.offsets {
            if o + STOCK_PROLOGUE.len() > image.len() {
                return Err(GateError::OutOfBounds(o));
            }
        }
        Ok(self.offsets.to_vec())
    }
    fn label(&self) -> &str {
        self.build
    }
}

/// Signature-based locator — the resilient path, to be derived and validated
/// on-device (M2). The stock prologue alone is not unique, so a usable
/// signature needs more of the evaluator body (or an anchor on a nearby string
/// / xref). Left unimplemented on purpose rather than shipping a guess.
pub struct SignatureLocator {
    pub pattern: Pattern,
}

impl GateLocator for SignatureLocator {
    fn locate(&self, image: &[u8]) -> Result<Vec<usize>, GateError> {
        match self.pattern.find_exactly(image, EVALUATOR_COUNT) {
            Ok(hits) => Ok(hits),
            Err(hits) => Err(GateError::WrongSiteCount(hits.len())),
        }
    }
    fn label(&self) -> &str {
        "signature"
    }
}

/// Per-build registry. Phoenix build 124398 (357.0_1.12.2) is validated against
/// the stock vs. patched `PhoenixFatClient` diff.
pub fn locator_for_build(build: &str) -> Result<Box<dyn GateLocator>, GateError> {
    match build {
        "124398" => Ok(Box::new(KnownOffsets {
            build: "124398",
            offsets: &[0x1bc_4c94, 0x1bc_4ce4],
        })),
        other => Err(GateError::UnknownBuild(other.to_owned())),
    }
}

/// What the patcher should do about the access gate, given the target build and
/// the `--skip-gate` flag. Keeps the decision testable and out of `main`.
pub enum GatePlan {
    /// Patch the gate with this locator.
    Patch(Box<dyn GateLocator>),
    /// Intentionally skip the gate (the reason is reported to the user).
    Skip(&'static str),
    /// No locator for this build and the user did not opt to skip — the caller
    /// should stop with guidance rather than guess at offsets.
    Unknown(String),
}

/// Decide the gate action. `--skip-gate` always wins (the gate is unnecessary
/// when the account already has Phoenix access, e.g. a sideloaded/TestFlight
/// build on an enabled account). Otherwise a known build is patched, and an
/// unknown build is reported so the caller can ask the user to pass
/// `--skip-gate` rather than patching the wrong bytes.
pub fn plan_gate(build: &str, skip: bool) -> GatePlan {
    if skip {
        return GatePlan::Skip("--skip-gate");
    }
    match locator_for_build(build) {
        Ok(loc) => GatePlan::Patch(loc),
        Err(_) => GatePlan::Unknown(build.to_owned()),
    }
}

/// Apply the gate patch to a copy of `image`, returning the new bytes and a
/// per-site outcome. Verifies each site holds the stock prologue (or is already
/// the stub) before touching it; refuses on anything else.
pub fn apply(image: &[u8], locator: &dyn GateLocator) -> Result<PatchOutcome, GateError> {
    let sites = locator.locate(image)?;
    if sites.len() != EVALUATOR_COUNT {
        return Err(GateError::WrongSiteCount(sites.len()));
    }
    let mut out = image.to_vec();
    let mut report = Vec::with_capacity(sites.len());
    for site in sites {
        let cur: [u8; 8] = out
            .get(site..site + 8)
            .ok_or(GateError::OutOfBounds(site))?
            .try_into()
            .unwrap();
        if cur == STUB_RETURN_TRUE {
            report.push((site, SiteOutcome::AlreadyPatched));
        } else if cur == STOCK_PROLOGUE {
            out[site..site + 8].copy_from_slice(&STUB_RETURN_TRUE);
            report.push((site, SiteOutcome::Patched));
        } else {
            return Err(GateError::UnexpectedBytes { site, found: cur });
        }
    }
    Ok((out, report))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_with_sites(sites: &[usize], fill: [u8; 8]) -> Vec<u8> {
        let max = sites.iter().copied().max().unwrap_or(0) + 16;
        let mut v = vec![0xffu8; max];
        for &s in sites {
            v[s..s + 8].copy_from_slice(&fill);
        }
        v
    }

    #[test]
    fn patches_stock_sites() {
        let sites = [0x40usize, 0x80];
        let img = image_with_sites(&sites, STOCK_PROLOGUE);
        let loc = KnownOffsets {
            build: "test",
            offsets: &[0x40, 0x80],
        };
        let (out, report) = apply(&img, &loc).unwrap();
        for &s in &sites {
            assert_eq!(&out[s..s + 8], &STUB_RETURN_TRUE);
        }
        assert!(report.iter().all(|(_, o)| *o == SiteOutcome::Patched));
    }

    #[test]
    fn idempotent_on_patched_sites() {
        let img = image_with_sites(&[0x40, 0x80], STUB_RETURN_TRUE);
        let loc = KnownOffsets {
            build: "t",
            offsets: &[0x40, 0x80],
        };
        let (_, report) = apply(&img, &loc).unwrap();
        assert!(report
            .iter()
            .all(|(_, o)| *o == SiteOutcome::AlreadyPatched));
    }

    #[test]
    fn refuses_unknown_bytes() {
        let img = image_with_sites(&[0x40, 0x80], [1, 2, 3, 4, 5, 6, 7, 8]);
        let loc = KnownOffsets {
            build: "t",
            offsets: &[0x40, 0x80],
        };
        assert!(matches!(
            apply(&img, &loc),
            Err(GateError::UnexpectedBytes { .. })
        ));
    }

    #[test]
    fn gate_plan_skip_wins_even_for_known_build() {
        assert!(matches!(plan_gate("124398", true), GatePlan::Skip(_)));
    }

    #[test]
    fn gate_plan_patches_known_build() {
        assert!(matches!(plan_gate("124398", false), GatePlan::Patch(_)));
    }

    #[test]
    fn gate_plan_unknown_build_without_skip() {
        match plan_gate("126234", false) {
            GatePlan::Unknown(b) => assert_eq!(b, "126234"),
            _ => panic!("expected Unknown for an unregistered build"),
        }
    }
}
