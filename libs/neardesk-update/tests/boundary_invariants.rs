//! Boundary invariants: the release gate for requirement 10's "automatic approval".
//!
//! Requirement 10 §二 allows an agent to sign and push **host** packages automatically, on the
//! condition that a gate runs **before signing**. These tests are that gate's executable half:
//! `cargo test --test boundary_invariants` must pass, or the release must not be signed.
//!
//! ## What this can and cannot prove — read before trusting it
//!
//! These are **tripwires over source text**, not a proof of behaviour. They catch the exact
//! changes that would silently turn requirement 05's structural guarantee into a promise:
//! replacing the pinned publisher key, adding a verification path with a caller-supplied key, or
//! smuggling key material into the tree. They do **not** prove that the code does nothing else
//! — a sufficiently determined change could keep every string below intact while behaving
//! differently, and no text check can see that.
//!
//! That limitation is why this gate is *necessary but not sufficient*: it sits in front of the
//! canary and the automatic rollback, and those remain mandatory (requirement 10 §一).
//!
//! ## Adding a check
//!
//! A check belongs here when a wrong value would be **catastrophic and silent**: the trust
//! anchor, a bypass of it, or key material. Checks for ordinary bugs belong in normal tests.

use std::path::{Path, PathBuf};

/// The reviewed publisher key, in the form a human can compare against the signing ceremony.
///
/// Changing this constant is itself a key rotation: it must be a deliberate, reviewed act, and
/// the release that carries it must be signed with the *old* key (or delivered by hand).
const EXPECTED_PUBLIC_KEY_HEX: &str =
    "d8a17171ffc483eedec6219760fc12e95960177158716db8dbe31ad44174f2c7";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Extracts the 32 bytes of `PUBLIC_KEY` from the crate source as lowercase hex.
fn pinned_key_hex(source: &str) -> String {
    let marker = "pub const PUBLIC_KEY: [u8; 32] = [";
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("PUBLIC_KEY declaration not found"))
        + marker.len();
    let end = start
        + source[start..]
            .find(']')
            .unwrap_or_else(|| panic!("PUBLIC_KEY array not terminated"));
    let mut bytes = Vec::new();
    for token in source[start..end].split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let hex = token
            .strip_prefix("0x")
            .unwrap_or_else(|| panic!("unexpected PUBLIC_KEY token {token:?}"));
        bytes.push(u8::from_str_radix(hex, 16).unwrap_or_else(|_| panic!("bad hex {hex:?}")));
    }
    assert_eq!(bytes.len(), 32, "PUBLIC_KEY must be exactly 32 bytes");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_pinned_publisher_key_is_the_reviewed_one() {
    let source = read("libs/neardesk-update/src/lib.rs");
    assert_eq!(
        pinned_key_hex(&source),
        EXPECTED_PUBLIC_KEY_HEX,
        "the update trust anchor changed. This is a key rotation: it must be reviewed by a \
         human and delivered out of band. An agent may not approve its own key rotation."
    );
}

#[test]
fn the_default_verification_path_uses_the_pinned_key() {
    let source = read("libs/neardesk-update/src/manifest.rs");
    assert!(
        source.contains("Self::verify_with_key(bytes, &PUBLIC_KEY, platform, now_unix)"),
        "VerifiedRelease::verify no longer verifies with the pinned PUBLIC_KEY"
    );
}

#[test]
fn verification_parameters_come_from_the_caller_not_the_environment() {
    // An environment override here would let one process (or one agent session) verify releases
    // against a key it chose, without changing any signed artifact.
    let source = read("libs/neardesk-update/src/manifest.rs");
    for needle in ["env::var", "option_env!", "std::env"] {
        assert!(
            !source.contains(needle),
            "manifest.rs reads {needle:?}; verification parameters must come from the caller"
        );
    }
}

#[test]
fn the_product_supplies_no_alternative_verifier() {
    // `verify_with_key` takes the public key as an argument. It is correct for the host helper
    // (which verifies against its registered baseline) and for tests, and it is a bypass if the
    // running product ever reaches it. Only test files may reference it from `src/`.
    let mut files = Vec::new();
    rust_files(&repo_root().join("src"), &mut files);
    assert!(!files.is_empty(), "src/ scan found no Rust files — check the path");

    let mut offenders = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        if !text.contains("verify_with_key") {
            continue;
        }
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let is_test_file = name.ends_with("_tests.rs") || name == "tests.rs";
        if !is_test_file {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "non-test product code references verify_with_key: {offenders:?}"
    );
}

#[test]
fn the_network_client_has_exactly_one_production_verifier() {
    let source = read("src/auto_update/network.rs");
    let occurrences = source.matches("fetch_verified(").count();
    assert_eq!(
        occurrences, 2,
        "expected exactly one definition and one production call of fetch_verified; a new call \
         site is a new verification path and must be reviewed"
    );
    assert!(
        source.contains("self.fetch_verified(base, platform, now, VerifiedRelease::verify)"),
        "the production call no longer passes the pinned verifier"
    );
}

#[test]
fn no_private_key_material_is_in_the_tree() {
    // The needle is assembled at runtime so this file does not match itself, and the gate's own
    // file is skipped as well: a scanner that trips on its own source is a scanner nobody keeps.
    let begin_pem = format!("BEGIN {}PRIVATE KEY", "");
    let begin_rsa = format!("BEGIN {}PRIVATE KEY", "RSA ");
    let this_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/boundary_invariants.rs");

    let mut files = Vec::new();
    rust_files(&repo_root().join("src"), &mut files);
    rust_files(&repo_root().join("libs"), &mut files);
    let mut offenders = Vec::new();
    for file in files {
        if file == this_file {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        if text.contains(&begin_pem) || text.contains(&begin_rsa) {
            offenders.push(file.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "private key material found in the source tree: {offenders:?}"
    );
}
