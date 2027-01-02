//! CRuby emit-and-run and Spinel RBS/syntax verification for boolean
//! predicate-alias narrowing.

use std::path::Path;
use std::process::Command;

use roundhouse::project::BuildTarget;

use super::predicate_alias_narrowing_app::{TEST, app};

fn check_ruby_syntax_under(dir: &Path) {
    for entry in std::fs::read_dir(dir).expect("read emitted dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            check_ruby_syntax_under(&path);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rb") {
            let output = Command::new("ruby")
                .args(["-c"])
                .arg(&path)
                .output()
                .expect("spawn ruby -c");
            assert!(
                output.status.success(),
                "ruby -c failed for {}:\n{}",
                path.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn predicate_alias_narrowing_runs_on_cruby() {
    app().run_test(TEST).assert_passes();
}

#[test]
fn predicate_alias_narrowing_emits_valid_spinel_ruby_and_rbs() {
    let (tree, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "unexpected diagnostics: {errors:?}");

    let rbs_path = tree.join("app/models/catalog_summary.rbs");
    let rbs = std::fs::read_to_string(&rbs_path)
        .unwrap_or_else(|e| panic!("missing {}: {e}", rbs_path.display()));
    roundhouse::rbs::parse_app_signatures(&rbs).expect("valid Spinel RBS sidecar");
    assert!(
        rbs.lines().any(|l| l.contains("def self.playable?:") && l.ends_with("-> bool")),
        "expected bool return for playable?:\n{rbs}"
    );
    assert!(
        rbs.lines().any(|l| l.contains("def self.display_name:") && l.ends_with("-> String")),
        "expected non-nil String return for display_name:\n{rbs}"
    );
    assert!(
        rbs.lines().any(|l| l.contains("def self.panel_for:") && l.ends_with("-> String")),
        "expected String return for panel_for:\n{rbs}"
    );
    assert!(
        rbs.lines().any(|l| l.contains("def self.ensure_hash:") && l.ends_with("-> String")),
        "expected String return for ensure_hash:\n{rbs}"
    );

    check_ruby_syntax_under(&tree.join("app"));
}
