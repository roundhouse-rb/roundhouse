//! `Model.new(assoc: record)` for a `belongs_to` an abstract parent model
//! declares sets the child's foreign key, as Rails' inherited writer does
//! (solid_queue 1.7.1's `ReadyExecution.create_or_find_by!(job: self)`), and
//! keeps the record, which the child saves first where it is new.

use super::emit_and_run;

const PARENT: &str = "class Remark < ApplicationRecord\n  self.abstract_class = true\n  belongs_to :article\nend\n";
const CHILD: &str = "class Note < Remark\nend\n";

// `Checked` has a `validate` in the place of the one which checks the article, `Memo` has none of its own.
const SAVED: &str = "class Saved < ApplicationRecord\n  self.abstract_class = true\n  belongs_to :article, optional: true, autosave: true\nend\n";
const CHECKED: &str = "class Checked < Saved\n  self.abstract_class = true\n  belongs_to :editor, class_name: \"Article\"\nend\n";
const PIN: &str = "class Pin < Saved\n  self.table_name = \"memos\"\nend\n";
const MEMO: &str = "class Memo < Checked\nend\n";

const SCRIPT: &str = r##"article = Article.create!(title: "Title", body: "A body long enough")
built = Note.new(article: article)
raise "built: #{built.article_id.inspect}" unless built.article_id == article.id
made = Note.create_or_find_by!(article: article)
raise "made: #{made.article_id.inspect}" unless made.article_id == article.id && Note.count == 1
article = Article.new(title: "New", body: "A body long enough")
note = Note.create!(article: article)
raise "kept: #{note.article.inspect}" unless note.article.equal?(article)
raise "saved: #{article.id.inspect}" unless article.persisted? && Note.find(note.id).article_id == article.id
article = Article.new(title: "New", body: "A body long enough")
pin = Pin.create!(article: article)
raise "autosaved: #{article.id.inspect}" unless article.persisted? && Pin.find(pin.id).article_id == article.id
count = Article.count
Memo.new(editor: pin.article, article: Article.new).save
raise "unchecked" unless Article.count == count
puts "inherited belongs_to passed"
"##;

#[test]
fn an_inherited_belongs_to_sets_the_foreign_key_from_new() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key",
            "  create_table \"notes\", force: :cascade do |t|\n    t.integer \"article_id\", null: false\n  end\n\n  create_table \"memos\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.integer \"editor_id\"\n  end\n\n  add_foreign_key",
        )
        .write("app/models/remark.rb", PARENT)
        .write("app/models/note.rb", CHILD)
        .write("app/models/saved.rb", SAVED)
        .write("app/models/checked.rb", CHECKED)
        .write("app/models/pin.rb", PIN)
        .write("app/models/memo.rb", MEMO)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("inherited belongs_to passed"), "{}", run.stdout);
}
