//! `CONST.each { |x| define_method(:"#{x}?") { … } }` in a `Data.define`
//! block: Ruby runs the block on the new class, so the loop defines the
//! class's methods, one per element of the enclosing body's literal constant.

use std::collections::HashMap;
use std::path::PathBuf;

const NESTED: &str = r##"class Preparation
  STATES = %w[done running failed pending].freeze

  Step = Data.define(:name, :state) do
    STATES.each { |state| define_method(:"#{state}?") { self.state == state } }

    def to_h
      { "name" => name, "state" => state }
    end
  end
end
"##;

fn ingest(source: &str, path: &str) -> roundhouse::App {
    let tree = HashMap::from([(PathBuf::from(path), source.as_bytes().to_vec())]);
    roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest")
}

#[test]
fn a_constant_loop_in_a_nested_data_block_defines_one_method_per_element() {
    for path in ["app/models/preparation.rb", "lib/preparation.rb"] {
        let app = ingest(NESTED, path);
        let step = app.library_classes.iter().find(|c| c.name.0.as_str() == "Preparation::Step")
            .unwrap_or_else(|| panic!("{path}: no Preparation::Step"));
        let names: Vec<_> = step.methods().map(|m| m.name.as_str().to_string()).collect();
        for name in ["done?", "running?", "failed?", "pending?", "to_h"] {
            assert!(names.iter().any(|n| n == name), "{path}: {names:?}");
        }
    }
}

fn errors(app: &mut roundhouse::App) -> Vec<roundhouse::diagnostic::Diagnostic> {
    roundhouse::session::analyze_and_lower(app);
    roundhouse::analyze::diagnose(app)
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == roundhouse::diagnostic::Severity::Error)
        .collect()
}

#[test]
fn the_unrolled_predicates_analyze_without_errors_and_emit_as_defs() {
    for path in ["app/models/preparation.rb", "lib/preparation.rb"] {
        let mut app = ingest(NESTED, path);
        let diagnostics = errors(&mut app);
        assert!(diagnostics.is_empty(), "{path}: {diagnostics:?}");
        let files = roundhouse::emit::ruby::emit_library(&app);
        let ruby = &files.iter().find(|f| f.path.to_string_lossy().ends_with("preparation.rb")).unwrap().content;
        for state in ["done", "running", "failed", "pending"] {
            assert!(ruby.contains(&format!("def {state}?")), "{path}: {ruby}");
        }
        assert!(!ruby.contains("define_method"), "{path}: {ruby}");
        assert_eq!(ruby.matches("Data.define").count(), 1, "{path}: {ruby}");
    }
}

fn refusal(source: &str) -> String {
    let tree = HashMap::from([(PathBuf::from("app/models/preparation.rb"), source.as_bytes().to_vec())]);
    match roundhouse::ingest::ingest_app_from_tree(tree) {
        Err(err) => err.to_string(),
        Ok(mut app) => format!("{:?}", errors(&mut app)),
    }
}

/// What the unroll cannot prove stays the refusal it was: a constant whose
/// value is not a literal, and a loop a bare `private` would reach into.
#[test]
fn loops_the_unroll_cannot_prove_stay_refused() {
    for source in [
        NESTED.replace("%w[done running failed pending].freeze", "Kinds.all"),
        NESTED.replace("  Step = Data.define(:name, :state) do\n", "  Step = Data.define(:name, :state) do\n    private\n"),
    ] {
        let message = refusal(&source);
        assert!(message.contains("Data.define blocks support only"), "{source}: {message}");
    }
}

#[test]
fn data_define_block_in_singleton_class_is_refused() {
    let source = r##"class Holder
  class << self
    STATES = %w[ready].freeze
    Item = Data.define(:name) do
      STATES.each { |s| define_method(:"#{s}?") { name == s } }
    end
  end
end
"##;
    let message = refusal(source);
    assert!(
        message.contains("class << self"),
        "expected singleton Data.define refusal, got: {message}"
    );
}

#[test]
fn implicit_private_hooks_keep_private_visibility_when_unrolled() {
    let source = r##"class Hooks
  NAMES = %i[initialize_copy initialize_dup].freeze

  Item = Data.define(:name) do
    NAMES.each { |hook| define_method(hook) { |_other| nil } }
  end
end
"##;
    let mut app = ingest(source, "app/models/hooks.rb");
    let diagnostics = errors(&mut app);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let item = app
        .library_classes
        .iter()
        .find(|c| c.name.0.as_str() == "Hooks::Item")
        .expect("Hooks::Item");
    for hook in ["initialize_copy", "initialize_dup"] {
        let m = item
            .methods()
            .find(|m| m.name.as_str() == hook)
            .unwrap_or_else(|| panic!("missing {hook}"));
        assert_eq!(m.visibility, roundhouse::dialect::MethodVisibility::Private, "{hook}");
    }
    let files = roundhouse::emit::ruby::emit_library(&app);
    let ruby = &files.iter().find(|f| f.path.to_string_lossy().ends_with("hooks.rb")).unwrap().content;
    assert!(!ruby.contains("public :initialize_copy"), "{ruby}");
    assert!(ruby.contains("private :initialize_copy"), "{ruby}");
}
