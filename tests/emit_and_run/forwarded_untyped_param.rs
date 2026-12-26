//! The Ruby lane of `support/forwarded_untyped_param_app.rs` (#2909), and the sidecar Spinel is given.

use roundhouse::project::BuildTarget;

use super::forwarded_untyped_param_app::{SCRIPT, app};

#[test]
fn a_parameter_only_a_forwarding_method_reaches_untyped_ships_untyped() {
    let (tree, _errors) = app().emit(BuildTarget::Spinel);
    let text = std::fs::read_to_string(tree.join("app/models/scope_finder.rbs")).expect("scope_finder sidecar");
    for line in [
        "def self.scope_for: (untyped obj)",
        // Handed on twice, from a method with a keyword beside the parameter.
        "def self.kept: (untyped obj) -> untyped",
        "def self.through_concern: (untyped obj)",
        // Every caller types this one.
        "def self.typed: (Article obj)",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

#[test]
fn a_forwarded_value_answers_as_ruby_does() {
    app().run_ruby(SCRIPT).assert_passes();
}
