use super::untyped_return_app::{PREFS_SCRIPT, SCALAR_SCRIPT, app};
use roundhouse::project::BuildTarget;

fn declared(target: BuildTarget, file: &str) -> String {
    let (emitted, errors) = app().emit(target);
    assert!(errors.is_empty(), "{errors:#?}");
    [emitted.join("sig/app/models").join(file), emitted.join("app/models").join(file)]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_else(|| panic!("{file} not emitted"))
}

/// The sidecar Spinel trusts declared `-> Symbol` for each of these, which `JSON.parse('{"lang":"ca"}')` answers with a String.
#[test]
fn a_return_with_an_untyped_path_is_declared_untyped() {
    for target in [BuildTarget::Spinel, BuildTarget::Ruby] {
        let rbs = declared(target, "prefs.rbs");
        for method in ["either", "ternary", "early", "branch", "rescued", "local", "passed_on"] {
            assert!(rbs.contains(&format!("def self.{method}: (untyped h) -> untyped")), "{target:?} {method}:\n{rbs}");
        }
        // Not where every path is typed, whatever the method reads.
        assert!(rbs.contains("def self.text: (untyped h) -> String"), "{target:?}:\n{rbs}");
        assert!(rbs.contains("def self.fixed: (untyped h) -> Symbol"), "{target:?}:\n{rbs}");
        // Through the ancestor's method where the class has none of its own.
        for (file, answer) in [("inherited_prefs.rbs", "untyped"), ("fixed_prefs.rbs", "Symbol")] {
            let rbs = declared(target, file);
            assert!(rbs.contains(&format!("def answer: (untyped h) -> {answer}")), "{target:?} {file}:\n{rbs}");
        }
    }
    let run = app().run_ruby(PREFS_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("untyped returns passed"));
}

/// The Integer hash one caller passes typed every arm, and the declared `Integer?` had Spinel read "101" as 101.
#[test]
fn a_return_one_caller_types_and_another_does_not_is_declared_untyped() {
    for target in [BuildTarget::Spinel, BuildTarget::Ruby] {
        let rbs = declared(target, "narrow.rbs");
        assert!(rbs.contains("def scalar_value: (untyped any_value) -> untyped"), "{target:?}:\n{rbs}");
        // `HashWithIndifferentAccess` is a Hash, so `is_a?(Hash)` does not leave the Integer hash alone.
        assert!(rbs.lines().any(|l| l.contains("def self.hash_value:") && l.ends_with("-> untyped")), "{target:?}:\n{rbs}");
    }
    let run = app().run_ruby(SCALAR_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("scalar arms passed"));
}
