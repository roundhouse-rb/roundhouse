//! A `has_many … through:` declared twice under one name: the last
//! declaration is the association, read, preloaded and written, as on Rails.

use super::emit_and_run;

#[test]
fn the_last_declaration_of_a_through_is_read() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"labels\", force: :cascade do |t|\n    t.string \"text\"\n  end\n\n  create_table \"labelings\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.integer \"label_id\"\n    t.integer \"old_label_id\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/label.rb", "class Label < ApplicationRecord\n  has_many :labelings\nend\n")
        .write(
            "app/models/labeling.rb",
            "class Labeling < ApplicationRecord\n  belongs_to :article\n  belongs_to :label, optional: true\n  belongs_to :old_label, class_name: \"Label\", optional: true\nend\n",
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            r#"class Article < ApplicationRecord
  has_many :labelings
  has_many :picked, -> { where(text: "a") }, through: :labelings, source: :label
  has_many :picked, -> { where(text: "b") }, through: :labelings, source: :label
  has_many :labels, through: :labelings
  has_many :labels, through: :labelings
  has_many :chosen, through: :labelings, source: :label
  has_many :chosen, -> { where(text: "b") }, through: :labelings, source: :label
  has_many :given, through: :labelings, source: :old_label
  has_many :given, through: :labelings, source: :label

  def self.read_labels
    article = Article.create!(title: "Labeled", body: "A body that is long enough")
    [ "a", "b" ].each { |text| Labeling.create!(article_id: article.id, label_id: Label.create!(text: text).id) }
    fresh = Article.find(article.id)
    preloaded = Article.includes(:picked).find(article.id)
    [ fresh.picked.map(&:text), fresh.labels.map(&:text).sort, preloaded.picked.map(&:text) ]
  end

  def self.preload_chosen
    Article.includes(:chosen).order(:id).last.chosen.map(&:text)
  end

  def self.write_given
    article = Article.create!(title: "Written", body: "A body that is long enough")
    label = Label.create!(text: "c")
    article.given = [ label ]
    row = Labeling.order(:id).last
    [ row.label_id == label.id, row.old_label_id, Article.find(article.id).given.map(&:text) ]
  end
"#,
        )
        .run_ruby(
            r#"got = Article.read_labels
raise got.inspect unless got == [["b"], ["a", "b"], ["b"]]
got = [Article.preload_chosen, Article.write_given]
raise got.inspect unless got == [["b"], [true, nil, ["c"]]]
puts "the last declaration is read"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("the last declaration is read"), "{}", run.stdout);
}

/// Rails keeps the `touch:` and `default:` callbacks of a `belongs_to` that a later one replaces, and not its `dependent:`.
#[test]
fn a_replaced_belongs_to_still_touches_and_defaults() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"notes\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.string \"text\"\n    t.integer \"old_editor_id\"\n    t.integer \"editor_id\"\n  end\n\n  create_table \"articles\"",
        )
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  belongs_to :article, default: -> { Article.create!(title: "first", body: "A body that is long enough") }, touch: true, optional: true
  belongs_to :article, optional: true
  belongs_to :editor, default: -> { Article.create!(title: "editor", body: "A body that is long enough") }, class_name: "Article", foreign_key: :old_editor_id, optional: true
  belongs_to :editor, class_name: "Article", foreign_key: :editor_id, optional: true
end
"#,
        )
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", "class Article < ApplicationRecord\n  has_many :notes, dependent: :destroy\n  has_many :notes\n  has_many :edits, class_name: \"Note\", foreign_key: :editor_id, dependent: :destroy\n  before_destroy :see\n  has_many :edits, class_name: \"Note\", foreign_key: :editor_id, dependent: :destroy\n\n  def self.seen\n    @seen ||= []\n  end\n\n  def see\n    Article.seen << Note.where(editor_id: id).count\n  end\n")
        .run_ruby(
            r#"note = Note.create!(text: "a")
raise note.article.inspect unless note.article&.title == "first"
article = Article.find(note.article_id)
article.update_columns(updated_at: Time.utc(2020, 1, 1))
Note.find(note.id).update!(text: "b")
raise article.updated_at.inspect unless article.reload.updated_at.year > 2020
Note.create!(article_id: article.id, editor_id: article.id)
article.destroy
raise "the replaced dependent: still ran" unless Note.exists?(note.id)
kept = Article.create!(title: "kept", body: "A body that is long enough")
raise "the default replaced a set key" unless Note.create!(editor_id: kept.id).editor == kept
raise "no default" unless Note.create!.editor&.title == "editor"
raise Article.seen.inspect unless Article.seen == [0]
puts "the callbacks stay"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("the callbacks stay"), "{}", run.stdout);
}
