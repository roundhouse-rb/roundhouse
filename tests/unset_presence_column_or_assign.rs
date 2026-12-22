//! A `null: false` integer column with `validates :position, presence: true`
//! is held nilable in `@position_raw` while its public getter returns
//! `@position_raw || 0`. Inside model callbacks such as
//! `before_validation :assign_position, on: :create`, writing
//! `self.position ||= ...` or checking `position.nil?` / `position.blank?`
//! must inspect `@position_raw` rather than the `0` fallback, otherwise `||=`
//! treats `0` as truthy, leaves `@position_raw` nil, and fails validation.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA_PATCH: &str = r#"  create_table "articles", force: :cascade do |t|
    t.string "title"
    t.text "body"
    t.integer "position", null: false
"#;

const ARTICLE_PATCH: &str = r#"class Article < ApplicationRecord
  validates :position, presence: true
  before_validation :assign_position, on: :create

  def position_unset?
    position.nil? && position.blank? && !position.present?
  end

  private
    def assign_position
      self.position ||= (Article.maximum(:position) || 0) + 1
    end
"#;

#[test]
fn unset_presence_column_or_assign_and_blank_checks_read_raw_slot() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\", force: :cascade do |t|\n    t.string \"title\"\n    t.text \"body\"\n",
            SCHEMA_PATCH,
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_PATCH,
        )
        .run_ruby(
            r#"
unsaved = Article.new(title: "Zero", body: "long enough body")
raise "expected unsaved position_unset?" unless unsaved.position_unset?

a1 = Article.create!(title: "First", body: "long enough body")
raise "expected position 1, got #{a1.position.inspect}" unless a1.position == 1

a2 = Article.create!(title: "Second", body: "long enough body")
raise "expected position 2, got #{a2.position.inspect}" unless a2.position == 2

a0 = Article.create!(title: "Explicit zero", body: "long enough body", position: 0)
raise "expected explicit 0 preserved, got #{a0.position.inspect}" unless a0.position == 0
raise "expected explicit 0 not unset" if a0.position_unset?

puts "unset presence or-assign ok"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "unset presence or-assign ok\n");
}
