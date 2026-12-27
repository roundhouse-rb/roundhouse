//! What a column holds after an assignment: a cast an app writes in its own method stays, and a String column casts.

use super::emit_and_run::real_blog;

#[test]
fn a_cast_the_app_writes_reaches_the_column() {
    let run = real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"marks\", force: :cascade do |t|\n    t.integer \"score\"\n  end\n\n  create_table \"articles\"",
        )
        .write(
            "app/models/mark.rb",
            "class Mark < ApplicationRecord\n  validates :score, numericality: true\n\n  def assign_from_text(text)\n    self.score = text.to_i\n  end\nend\n",
        )
        .run_ruby(r####"mark = Mark.new
mark.assign_from_text("abc")
raise [mark.score, mark.errors.full_messages].inspect unless mark.valid? && mark.score == 0
raise "a text" if Mark.new(score: "abc").valid?
puts "CAST_OK"
"####);
    run.assert_passes();
    assert!(run.stdout.contains("CAST_OK"), "{}", run.stdout);
}

#[test]
fn a_string_column_with_a_default_holds_what_it_is_given_as_a_string() {
    let run = real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"marks\", force: :cascade do |t|\n    t.string \"word\", default: \"none\"\n    t.integer \"n\", default: 3\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/mark.rb", "class Mark < ApplicationRecord\nend\n")
        .run_ruby(
            r##"
held = [Mark.new(word: 999).word, Mark.new(word: :sym).word, Mark.new.word, Mark.new(word: nil).word, Mark.new(n: "7").n]
raise held.inspect unless held == ["999", "sym", "none", nil, 7]
puts "WORD_OK"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("WORD_OK"), "{}", run.stdout);
}
