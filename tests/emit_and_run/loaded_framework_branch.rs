//! A class-body branch on a framework constant the app loads
//! (`Object.const_defined?(:ActiveModel)`): the branch Ruby takes is the body.

use super::loaded_framework_branch_app::{SCRIPT, app};

#[test]
fn a_branch_on_a_loaded_framework_is_the_body_ruby_takes() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// A constant no framework of the app defines keeps the branch a load-time conditional, refused as before.
#[test]
fn a_branch_on_another_constant_stays_refused() {
    let source = "module Describing\nend\n\nclass ShelfItem\n  if Object.const_defined?(:SomeGem)\n    extend Describing\n  else\n    def label\n      \"plain\"\n    end\n  end\nend\n";
    let err = roundhouse::ingest::ingest_library_classes(source.as_bytes(), "shelf_item.rb").err().map(|e| e.to_string()).unwrap_or_default();
    assert!(err.contains("load-time conditional definition"), "{err}");
}

/// Not a path that asks of anything but the top level or a constant: an `Object` inside a namespace is a module of its
/// own, and a value parent (`Module.new::X`) is no constant path; both keep the branch undecided, refused as before.
#[test]
fn a_branch_on_a_namespaced_object_or_a_value_parent_stays_refused() {
    for predicate in ["ActiveSupport::Object.const_defined?(:CurrentAttributes)", "defined?(Module.new::ActiveSupport::CurrentAttributes)"] {
        let source = format!("module Describing\nend\n\nclass ShelfItem\n  if {predicate}\n    extend Describing\n  else\n    def label\n      \"plain\"\n    end\n  end\nend\n");
        let err = roundhouse::ingest::ingest_library_classes(source.as_bytes(), "shelf_item.rb").err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err.contains("load-time conditional definition"), "{predicate}: {err}");
    }
}

/// A file `config/application.rb` requires above its `rails` require runs before the frameworks load: its branch on
/// `ActiveModel` is not decided by them, and stays the reported load-time conditional.
#[test]
fn a_file_required_before_rails_keeps_its_branch_undecided() {
    let errors = app()
        .edit("config/application.rb", "require \"rails/all\"\n", "require_relative \"early\"\nrequire \"rails/all\"\n")
        .write("config/early.rb", "module Describing\nend\n\nclass EarlyItem\n  if Object.const_defined?(:ActiveModel)\n    extend Describing\n  else\n    def label\n      \"plain\"\n    end\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("load-time conditional definition")), "{errors:#?}");
}

/// Nor a file such a boot file requires in turn (`config/early.rb` requiring `lib/tasks/setup.rb`): it runs before the
/// frameworks load as well.
#[test]
fn a_file_required_through_a_file_before_rails_keeps_its_branch_undecided() {
    let errors = app()
        .edit("config/application.rb", "require \"rails/all\"\n", "require_relative \"early\"\nrequire \"rails/all\"\n")
        .write("config/early.rb", "require_relative \"../lib/tasks/setup\"\n")
        .write("lib/tasks/setup.rb", "module Describing\nend\n\nclass SetupItem\n  if Object.const_defined?(:ActiveModel)\n    extend Describing\n  else\n    def label\n      \"plain\"\n    end\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("load-time conditional definition")), "{errors:#?}");
}
