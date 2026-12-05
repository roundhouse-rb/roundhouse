//! An interpolated `safe_constantize` answers one of the classes its literal parts fit, or nil. Untyped, the
//! relation built on it took the type a shared helper's other caller gave it, and `map(&:job)` was refused
//! against that class.

use super::interpolated_constantize_app::{app, SCRIPT};
use roundhouse::project::BuildTarget;

#[test]
fn a_relation_on_an_interpolated_constantize_keeps_its_classes() {
    let (emitted, errors) = app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let sig = std::fs::read_to_string(emitted.join("sig/app/models/comment_finder.rbs")).unwrap();
    assert!(sig.contains("def execution_class_by_status: () -> (singleton(Comment) | singleton(FirstComment) | singleton(SecondComment) | nil)"), "{sig}");
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("interpolated constantize passed"), "{}", run.stdout);
}

const NAMESPACED: &str = "class CommentLookup\n  def initialize(namespace)\n    @namespace = namespace\n  end\n\n  def klass\n    \"#{@namespace}::Comment\".safe_constantize\n  end\nend\n";

/// An empty hole before `::` leaves a leading `::`, which constantize drops: the top-level class is a candidate.
#[test]
fn an_empty_namespace_hole_still_reaches_the_top_level_class() {
    let (emitted, errors) = super::emit_and_run::real_blog().write("app/models/comment_lookup.rb", NAMESPACED).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let sig = std::fs::read_to_string(emitted.join("sig/app/models/comment_lookup.rbs")).unwrap();
    assert!(sig.contains("def klass: () -> singleton(Comment)?"), "{sig}");
}

/// A `constantize` the app gives String answers what it returns, not the class candidates.
#[test]
fn an_apps_own_string_constantize_is_left_alone() {
    let (emitted, errors) = super::emit_and_run::real_blog()
        .write("config/initializers/string_ext.rb", "require_relative \"../../lib/string_constantize\"\n")
        .write("lib/string_constantize.rb", "class String\n  def safe_constantize\n    length\n  end\nend\n")
        .write("app/models/comment_lookup.rb", NAMESPACED)
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let sig = std::fs::read_to_string(emitted.join("sig/app/models/comment_lookup.rbs")).unwrap();
    assert!(!sig.contains("singleton(Comment)"), "{sig}");
}

const INHERITED: &str = "class Parent\n  class Note\n    def self.label\n      \"parent note\"\n    end\n  end\nend\n\nclass Child < Parent\n  class OtherNote\n  end\nend\n\nclass NoteLookup\n  def initialize(prefix)\n    @prefix = prefix\n  end\n\n  def klass\n    \"Child::#{@prefix}Note\".constantize\n  end\nend\n";

/// `Child::Note` names `Parent::Note` through Child's ancestors, so the inherited class is a candidate too.
#[test]
fn a_nested_segment_reaches_its_namespaces_inherited_class() {
    let overlay = || super::emit_and_run::real_blog().write("app/models/note_lookup.rb", INHERITED);
    let (emitted, errors) = overlay().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let sig = std::fs::read_to_string(emitted.join("sig/app/models/note_lookup.rbs")).unwrap();
    assert!(sig.contains("singleton(Parent::Note)") && sig.contains("singleton(Child::OtherNote)"), "{sig}");
    let run = overlay().run_ruby("raise \"inherited\" unless NoteLookup.new(\"\").klass.label == \"parent note\"\nputs \"inherited note passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("inherited note passed"), "{}", run.stdout);
}
