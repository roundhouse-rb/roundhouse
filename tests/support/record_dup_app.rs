//! `record.dup` is Rails' (`Core#initialize_dup`, `Timestamp#initialize_dup`): a new record with no primary key,
//! timestamps or associations, its attributes pending, whose save inserts a row of its own. Ruby's own `dup` kept the
//! id and persisted flag, so saving the copy rewrote the original's row, and the copy shared the original's held
//! associations; the copy keeps the source's last save's changes, as Rails' does. The expected values are ActiveRecord 8.1.4.1's. Shared by `emit_and_run::record_dup` (ruby) and the
//! Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        "  validates :title, presence: true\n\n  def self.dup_probe\n    a = Article.create!(title: \"Title\", body: \"Body long enough for validation.\")\n    a.comments.create!(commenter: \"x\", body: \"y\")\n    d = a.dup\n    first = [d.id, d.new_record?, d.persisted?, d.title, d.created_at, d.updated_at, d.comments.size, d.changed.sort]\n    d.save!\n    second = [d.id == a.id, Article.count, a.reload.title]\n    f = Article.new(title: \"Fresh\", body: \"Body long enough for validation.\")\n    f.comments << Comment.new(commenter: \"ann\", body: \"one\")\n    c = f.dup\n    c.comments << Comment.new(commenter: \"cal\", body: \"two\")\n    made = Article.create!(title: \"old\", body: \"Body long enough for validation.\")\n    m = made.dup\n    created = [m.id_previously_changed?, m.saved_changes.keys.sort == made.saved_changes.keys.sort, m.saved_changes.key?(\"title\")]\n    made.update!(title: \"new\")\n    u = made.dup\n    updated = [u.title_previously_was, u.saved_changes.keys.sort, u.saved_change_to_title?, u.id_previously_changed?, u.changed.sort, u.title_was]\n    [first, second, [f.comments.size, c.comments.size], created, updated]\n  end\n",
    )
}

pub const SCRIPT: &str = r#"Article.delete_all
got = Article.dup_probe
want = [[nil, true, false, "Title", nil, nil, 0, ["body", "title"]], [false, 2, "Title"], [1, 1],
  [true, true, true],
  ["old", ["title", "updated_at"], true, false, ["body", "title"], nil]]
raise "got #{got.inspect}" unless got == want
puts "dup passed"
"#;

/// An `after_initialize` that pushes onto a has_many runs on the copy with its associations already cleared, as Rails'
/// `Associations#initialize_dup` empties them before the callback: the source keeps its one child, the copy gets its own.
pub fn callback_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        "  validates :title, presence: true\n  after_initialize :seed_comment\n\n  def seed_comment\n    comments << Comment.new(commenter: \"seed\", body: \"seeded\") if new_record?\n  end\n\n  def self.callback_probe\n    f = Article.new(title: \"Fresh\", body: \"Body long enough for validation.\")\n    d = f.dup\n    [f.comments.size, d.comments.size]\n  end\n",
    )
}

pub const CALLBACK_SCRIPT: &str = r#"got = Article.callback_probe
raise "got #{got.inspect}" unless got == [1, 1]
puts "dup callback passed"
"#;

/// A model under another model (STI) clears the association its parent declares on a dup too: the copy and the
/// source hold one child each. Pushed and counted through the parent's own methods, where `comments` is the parent's.
pub fn sti_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n    t.text \"body\"\n", "    t.string \"title\"\n    t.text \"body\"\n    t.string \"type\"\n")
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def add_comment(comment)\n    comments << comment\n    self\n  end\n\n  def comment_count\n    comments.size\n  end\n",
        )
        .write(
            "app/models/featured_article.rb",
            "class FeaturedArticle < Article\n  def self.sti_probe\n    f = FeaturedArticle.new(title: \"Featured\", body: \"Body long enough for validation.\")\n    f.add_comment(Comment.new(commenter: \"a\", body: \"one\"))\n    d = f.dup\n    d.add_comment(Comment.new(commenter: \"b\", body: \"two\"))\n    [f.comment_count, d.comment_count, d.class.name]\n  end\nend\n",
        )
}

pub const STI_SCRIPT: &str = r#"got = FeaturedArticle.sti_probe
raise "got #{got.inspect}" unless got == [1, 1, "FeaturedArticle"]
puts "dup sti passed"
"#;

/// A dup leaves the original's clone peers and its rollback snapshot behind, and clears the declared primary key
/// alone, as Rails' copy shares nothing with the source: clearing the copy's key does not reach the original or its
/// clone, a rollback of the copy's save puts back no state of the original's, and `id` beside `self.primary_key =
/// "key"` keeps its value.
pub fn edges_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"comments\"",
            "  create_table \"codes\", force: :cascade do |t|\n    t.string \"key\"\n    t.string \"label\"\n  end\n\n  create_table \"comments\"",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def self.clone_probe\n    a = Article.create!(title: \"t\", body: \"Body long enough for validation.\")\n    b = a.clone\n    d = a.dup\n    [a.id.nil?, b.id.nil?, d.id, a.created_at.nil?, b.title]\n  end\n\n  def self.rollback_probe\n    a = Article.create!(title: \"old\", body: \"Body long enough for validation.\")\n    d = nil\n    Article.transaction do\n      a.update!(title: \"mid\")\n      d = a.dup\n      d.title = \"new\"\n      d.save!\n      raise ActiveRecord::Rollback\n    end\n    [d.title, d.title_was, d.new_record?]\n  end\n",
        )
        .write(
            "app/models/code.rb",
            "class Code < ApplicationRecord\n  self.primary_key = \"key\"\n\n  def self.key_probe\n    c = Code.create!(key: \"k1\", label: \"l\")\n    d = c.dup\n    [d.key, d.label, d.read_attribute(\"id\").nil?]\n  end\nend\n",
        )
}

pub const EDGES_SCRIPT: &str = r#"got = [Article.clone_probe, Article.rollback_probe, Code.key_probe]
want = [[false, false, nil, false, "t"], ["new", nil, true], [nil, "l", false]]
raise "got #{got.inspect}" unless got == want
puts "dup edges passed"
"#;
