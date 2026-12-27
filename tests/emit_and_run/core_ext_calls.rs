use super::core_ext_calls_app::{app, SCRIPT};

#[test]
fn array_string_hash_and_integer_core_ext_answer_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("core ext calls passed"), "{}", run.stdout);
}

/// A held `comments` may be a Relation, and an Array of records has no runtime for these.
#[test]
fn calls_the_lowering_leaves_keep_their_errors() {
    let (_emitted, errors) = super::emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true

  def held_core_ext
    held = comments
    held.extract! { |comment| comment.id == 1 }
  end
",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    // `in_order_of` runs on one: `in_order_of`'s own test.
    assert!(errors.iter().any(|e| e.contains("`extract!`")), "{errors:#?}");
}
