//! Validation against real Phoenix binaries.
//!
//! These tests are `#[ignore]` so the normal suite stays self-contained; they
//! run only when the binary paths are provided, and they prove the patcher's
//! output matches a known-good patched binary byte-for-byte.
//!
//! Run with:
//! ```text
//! MOTH_PHOENIX_EXEC=/path/to/Discord \
//! MOTH_PHOENIX_FATCLIENT=/path/to/PhoenixFatClient \
//! MOTH_SUNBIRD_FATCLIENT=/path/to/patched/PhoenixFatClient \
//!   cargo test -p moth-patcher -- --ignored --nocapture
//! ```

use moth_patcher::gate::{self, STOCK_PROLOGUE, STUB_RETURN_TRUE};
use moth_patcher::moth_macho;

fn env_bytes(key: &str) -> Option<Vec<u8>> {
    let path = std::env::var(key).ok()?;
    Some(std::fs::read(path).expect("read binary named by env var"))
}

#[test]
#[ignore = "needs real Phoenix binaries via env vars"]
fn inject_adds_weak_loader_without_resizing() {
    let Some(exe) = env_bytes("MOTH_PHOENIX_EXEC") else {
        eprintln!("skip: set MOTH_PHOENIX_EXEC");
        return;
    };
    let name = "@executable_path/Frameworks/libmoth.dylib";
    let before = moth_macho::parse(&exe).unwrap();
    let patched = moth_macho::inject_weak_dylib(&exe, name).unwrap();
    let after = moth_macho::parse(&patched).unwrap();

    assert_eq!(patched.len(), exe.len(), "file size must be unchanged");
    assert_eq!(after.ncmds, before.ncmds + 1);
    let injected = after
        .dylibs
        .iter()
        .find(|d| d.name == name)
        .expect("loader present");
    assert!(injected.weak, "loader must be weak-linked");
    eprintln!("OK: {} load commands -> {}", before.ncmds, after.ncmds);
}

#[test]
#[ignore = "needs real Phoenix binaries via env vars"]
fn gate_patch_equals_known_good() {
    let Some(stock) = env_bytes("MOTH_PHOENIX_FATCLIENT") else {
        eprintln!("skip: set MOTH_PHOENIX_FATCLIENT");
        return;
    };

    let locator = gate::locator_for_build("124398").unwrap();
    let (patched, report) = gate::apply(&stock, locator.as_ref()).unwrap();

    assert_eq!(patched.len(), stock.len());
    assert_eq!(report.len(), gate::EVALUATOR_COUNT);
    assert!(report.iter().all(|(_, o)| *o == gate::SiteOutcome::Patched));

    // Every site now holds the return-true stub...
    for (site, _) in &report {
        assert_eq!(&patched[*site..*site + 8], &STUB_RETURN_TRUE);
        assert_eq!(&stock[*site..*site + 8], &STOCK_PROLOGUE);
    }
    // ...and nothing else changed.
    let diff_sites: Vec<usize> = (0..stock.len())
        .filter(|&i| stock[i] != patched[i])
        .collect();
    let expected: Vec<usize> = report
        .iter()
        .flat_map(|(s, _)| {
            (0..8).filter_map(move |k| (STOCK_PROLOGUE[k] != STUB_RETURN_TRUE[k]).then_some(s + k))
        })
        .collect();
    assert_eq!(diff_sites, {
        let mut e = expected.clone();
        e.sort_unstable();
        e
    });

    // If a known-good patched binary is provided, match it byte-for-byte at sites.
    if let Some(good) = env_bytes("MOTH_SUNBIRD_FATCLIENT") {
        for (site, _) in &report {
            assert_eq!(
                &patched[*site..*site + 8],
                &good[*site..*site + 8],
                "patched bytes must equal the known-good patch at {site:#x}"
            );
        }
        // Re-applying to the already-patched binary must be a no-op report.
        let (_, report2) = gate::apply(&good, locator.as_ref()).unwrap();
        assert!(report2
            .iter()
            .all(|(_, o)| *o == gate::SiteOutcome::AlreadyPatched));
        eprintln!("OK: matches known-good patch and is idempotent");
    }
    eprintln!(
        "OK: {} gate sites patched, {} bytes changed",
        report.len(),
        diff_sites.len()
    );
}
