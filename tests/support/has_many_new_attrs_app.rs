//! `Model.new(tags: [...])` assigns a has_many through its writer, as Rails' mass assignment does: a through
//! association's collection writer on a new record, the same as `record.tags = [...]`. The key was skipped and the
//! records dropped silently. An unsaved target is saved before its join row, as Rails' autosave does. A direct
//! has_many's key goes through its writer too, and either kind's new records are validated with the owner (Rails'
//! has_many `validate: true` default: "Comments is invalid", "Tags is invalid"), except a stored target with nothing to save, which
//! Rails' association_valid? lets an owner reference even when it no longer validates. The expected values are ActiveRecord 8.1.4.1's. Shared by
//! `emit_and_run::has_many_new_attrs` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\n  has_many :taggings\n  has_many :articles, through: :taggings\n  validates :tag, presence: true\n  validate :check_twice\n  after_commit :boom\n\n  def boom\n    raise ActiveRecord::RecordInvalid, self if tag == \"boom\"\n  end\n\n  def check_twice\n    @checks = (@checks || 0) + 1\n    errors.add(:tag, \"changed\") if tag == \"flaky\" && @checks > 1\n  end\nend\n")
        .write("app/models/comment.rb", "class Comment < ApplicationRecord\n  belongs_to :article\n  validates :body, presence: true\nend\n")
        .write("app/models/tagging.rb", "class Tagging < ApplicationRecord\n  belongs_to :article\n  belongs_to :tag\nend\n")
        .write(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n  has_many :taggings\n  has_many :tags, through: :taggings\n  has_many :fixed_tags, -> { where(tag: \"fixed\") }, through: :taggings, source: :tag\n  has_many :second_tags, -> { where(tag: \"first\") }, through: :taggings, source: :tag\n  has_many :second_tags, -> { where(tag: \"second\").order(:id) }, through: :taggings, source: :tag\n  has_many :comments\n\n  def self.probe\n    t = Tag.create!(tag: \"ruby\")\n    a = Article.new(title: \"x\", tags: [Tag.last])\n    b = Article.new(title: \"y\")\n    b.tags = [t]\n    [a.tags.map(&:tag), a.tags.size, b.tags.map(&:tag), a.new_record?]\n  end\n\n  def self.unsaved_probe\n    a = Article.new(title: \"z\", tags: [Tag.new(tag: \"new\")])\n    a.save!\n    b = Article.new(title: \"w\")\n    b.tags = [Tag.new(tag: \"later\")]\n    b.save!\n    [Tag.count, Tagging.count, Article.find(a.id).tags.map(&:tag), Article.find(b.id).tags.map(&:tag)]\n  end\n\n  def self.validate_probe\n    a = Article.new(title: \"v\", comments: [Comment.new(body: nil)])\n    r1 = [a.save, a.errors.full_messages]\n    b = Article.new(title: \"v\", tags: [Tag.new(tag: nil)])\n    r2 = [b.save, b.errors.full_messages]\n    c = Article.new(title: \"v\", comments: [Comment.new(body: \"ok\")])\n    c.save!\n    d = Article.new(title: \"r\")\n    t = Tag.new(tag: \"r\")\n    d.tags = [t]\n    t.articles = [d]\n    [r1, r2, Article.find(c.id).comments.map(&:body), Comment.count, d.valid?]\n  end\n\n  def self.redeclared_build_probe\n    Article.create!(title: \"r\").second_tags.build({}).tag\n  end\n\n  def self.scoped_build_probe\n    s = Article.create!(title: \"s\")\n    s.fixed_tags.build\n    s.fixed_tags.build(tag: \"other\")\n    s.save!\n    [Article.find(s.id).fixed_tags.map(&:tag), Tag.where(tag: [\"fixed\", \"other\"]).order(:id).map(&:tag)]\n  end\n\n  def self.build_probe\n    d = Article.create!(title: \"b\")\n    d.tags.build(tag: \"x\")\n    r1 = d.save\n    n1 = Article.find(d.id).tags.map(&:tag)\n    d.tags.build(tag: nil)\n    r2 = [d.save, d.errors.full_messages]\n    e = Article.new(title: \"e\")\n    e.tags.build(tag: \"y\")\n    e.save!\n    f = Article.create!(title: \"f\")\n    f.tags.build(tag: \"gone\")\n    f.tags = []\n    f.save!\n    k = Article.create!(title: \"k\")\n    k.tags.build(tag: \"flaky\")\n    r3 = [k.save, Tag.where(tag: \"flaky\").count]\n    m = Article.create!(title: \"m\")\n    m.tags.build(tag: \"flaky\")\n    begin\n      m.save!\n      r3 << \"saved\"\n    rescue ActiveRecord::RecordInvalid => error\n      r3 << error.record.class.name\n    end\n    begin\n      r3 << Tag.new(tag: \"boom\").save\n    rescue ActiveRecord::RecordInvalid\n      r3 << \"raised\"\n    end\n    r3 << Tag.where(tag: \"boom\").count\n    [r1, n1, r2, Article.find(e.id).tags.map(&:tag), Tag.where(tag: \"gone\").count, r3]\n  end\n\n  def self.stale_probe\n    t = Tag.new(tag: nil)\n    t.save(validate: false)\n    a = Article.new(title: \"p\", tags: [Tag.find(t.id)])\n    r1 = a.save\n    b = Article.new(title: \"q\")\n    u = Tag.find(t.id)\n    u.tag = \"\"\n    b.tags = [u]\n    r2 = [b.save, b.errors.full_messages]\n    c = Comment.new(body: nil)\n    c.save(validate: false)\n    d = Article.new(title: \"c\", comments: [Comment.find(c.id)])\n    [r1, r2, d.save]\n  end\nend\n",
        )
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"articles\", force: :cascade do |t|\n    t.string \"title\"\n  end\n  create_table \"tags\", force: :cascade do |t|\n    t.string \"tag\"\n  end\n  create_table \"taggings\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.integer \"tag_id\"\n  end\n  create_table \"comments\", force: :cascade do |t|\n    t.integer \"article_id\"\n    t.string \"body\"\n  end\nend\n")
}

pub const SCRIPT: &str = r#"got = Article.probe
raise "got #{got.inspect}" unless got == [["ruby"], 1, ["ruby"], true]
unsaved = Article.unsaved_probe
raise "unsaved got #{unsaved.inspect}" unless unsaved == [3, 2, ["new"], ["later"]]
validated = Article.validate_probe
raise "validated got #{validated.inspect}" unless validated == [[false, ["Comments is invalid"]], [false, ["Tags is invalid"]], ["ok"], 1, true]
built = Article.build_probe
raise "built got #{built.inspect}" unless built == [true, ["x"], [false, ["Tags is invalid"]], ["y"], 0, [false, 0, "Article", "raised", 1]]
scoped = Article.scoped_build_probe
raise "scoped got #{scoped.inspect}" unless scoped == [["fixed"], ["fixed", "other"]]
redeclared = Article.redeclared_build_probe
raise "redeclared got #{redeclared.inspect}" unless redeclared == "second"
stale = Article.stale_probe
raise "stale got #{stale.inspect}" unless stale == [true, [false, ["Tags is invalid"]], false]
puts "new attrs passed"
"#;
