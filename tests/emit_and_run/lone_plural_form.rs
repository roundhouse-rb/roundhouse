//! #944, over `support/lone_plural_form_app.rs`.

use super::emit_and_run;
use super::lone_plural_form_app::{app, SCRIPT};

#[test]
fn a_counted_entry_with_one_form_answers_the_counts_it_has() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("lone plural forms passed"), "{}", run.stdout);
}

/// A node with neither form is still no plural entry: I18n raises for every count.
#[test]
fn a_node_without_either_form_stays_an_error() {
    let errors = app().edit("config/locales/widgets.yml", "      one: \"just one\"\n", "      few: \"a few\"\n").check_errors();
    assert!(errors.iter().any(|e| e.contains("`widgets.lone` names a subtree")), "{errors:?}");
}

/// An entry with one form, under a name the key's fixed end rules out, does not send the call to run time.
#[test]
fn an_entry_the_key_cannot_name_leaves_the_call_folded() {
    let (_, errors) = emit_and_run::real_blog()
        .write(
            "config/locales/widgets.yml",
            "en:\n  widgets:\n    good:\n      label:\n        one: \"one good\"\n        other: \"%{count} good\"\n    unrelated:\n      other: \"%{count} others\"\n",
        )
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  validates :title, presence: true\n\n  def self.named_text(name, count)\n    I18n.t(\"widgets.#{name}.label\", count: count)\n  end\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
}
