//! Gems' own test files, unmodified, against the runtime an emitted Ruby
//! tree ships, each file held to its ledger. `scripts/upstream-suite` does
//! the work; docs/development/upstream-suites.md describes a suite.

#[path = "support/prerequisite.rs"]
mod prerequisite;

use std::process::{Command, Output};

/// Each suite with what its runner loads.
const SUITES: [(&str, &str, &str); 5] = [
    ("activesupport", "require 'minitest'; require 'sqlite3'", "ruby with the minitest and sqlite3 gems"),
    ("audited", "require 'rspec'; require 'sqlite3'", "ruby with the rspec and sqlite3 gems"),
    ("delayed_job", "require 'rspec'; require 'active_record'; require 'sqlite3'", "ruby with the rspec, activerecord and sqlite3 gems"),
    ("globalid", "require 'minitest'; require 'sqlite3'", "ruby with the minitest and sqlite3 gems"),
    (
        "kt-paperclip",
        "require 'rspec'; require 'active_record'; require 'sqlite3'; require 'marcel'; exit system('convert -version', out: File::NULL) && system('identify -version', out: File::NULL)",
        "ruby with the rspec, activerecord, sqlite3 and marcel gems, and ImageMagick's convert and identify",
    ),
];

fn upstream_suite(args: &[&str]) -> Option<Output> {
    let (_, probe, needs) = SUITES.iter().find(|(name, ..)| *name == args[0]).expect("a suite in SUITES");
    let probe = Command::new("ruby").args(["-e", probe]).output();
    if !probe.is_ok_and(|o| o.status.success()) {
        prerequisite::missing(needs);
        return None;
    }
    let output = Command::new("ruby")
        .arg("scripts/upstream-suite")
        .args(args)
        .args(["--roundhouse", env!("CARGO_BIN_EXE_roundhouse")])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run scripts/upstream-suite");
    Some(output)
}

#[test]
fn every_suite_has_a_test() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/upstream");
    let mut found: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    found.sort();
    assert_eq!(found, SUITES.map(|(name, ..)| name.to_string()));
}

#[test]
fn kt_paperclips_specs_match_their_ledger() {
    let Some(output) = upstream_suite(&["kt-paperclip"]) else { return };
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("spec/paperclip/integration_spec.rb: 20/34 pass"), "{text}");
}

/// Against models the compiler wrote, from `tests/upstream/audited/app`.
#[test]
fn auditeds_specs_match_their_ledger() {
    let Some(output) = upstream_suite(&["audited"]) else { return };
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("spec/audited/auditor_spec.rb: 65/142 pass"), "{text}");
}

#[test]
fn delayed_jobs_specs_match_their_ledger() {
    let Some(output) = upstream_suite(&["delayed_job"]) else { return };
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("spec/message_sending_spec.rb: 8/13 pass"), "{text}");
}

#[test]
fn active_supports_tests_match_their_ledger() {
    let Some(output) = upstream_suite(&["activesupport"]) else { return };
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("activesupport/test/number_helper_test.rb: 24/24 pass"), "{text}");
}

#[test]
fn globalids_tests_match_their_ledger() {
    let Some(output) = upstream_suite(&["globalid"]) else { return };
    let text = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("test/cases/signed_global_id_test.rb: 27/27 pass"), "{text}");
}
