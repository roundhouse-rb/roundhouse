//! `merge` puts the other relation's condition in the place of this one's on the same column. Both were asked, which most
//! often no row met. Also `exists?` given a statement, and `include?` of a relation with a limit. The answers are Rails 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.string "title"
    t.integer "status", default: 0, null: false
    t.boolean "active", default: true, null: false
    t.integer "author_id"
  end
  create_table "stats", force: :cascade do |t|
    t.integer "post_id"
    t.integer "count", default: 0, null: false
  end
  create_table "authors", force: :cascade do |t|
    t.string "name"
  end
end
"##;

const POST: &str = r##"class Post < ApplicationRecord
  enum :status, { draft: 0, live: 1 }
  belongs_to :author, optional: true

  scope :titled, ->(title) { where(title: title) }
  scope :active, -> { where(active: true) }
  scope :by_title, -> { order(:title) }
end
"##;

const AUTHOR: &str = r##"class Author < ApplicationRecord
  has_many :posts

  scope :named, ->(name) { where(name: name) }
end
"##;

const PROBE: &str = r##"class Probe
  def self.titles(posts) = posts.sort_by(&:id).map(&:title)

  def self.run
    out = []
    ann = Author.create!(name: "ann")
    bob = Author.create!(name: "bob")
    a = Post.create!(title: "a", author: ann)
    b = Post.create!(title: "b", author: bob, status: :live)
    c = Post.create!(title: "c", author: ann, active: false)
    out << ["the later wins", titles(Post.where(title: "a").merge(Post.where(title: "b"))), titles(Post.titled("a").merge(Post.titled("c")))].inspect
    out << ["a list", titles(Post.where(id: [a.id, b.id]).merge(Post.where(id: c.id))), titles(Post.where(id: a.id).merge(Post.where(id: [b.id, c.id])))].inspect
    out << ["others stay", titles(Post.where(title: "a", active: true).merge(Post.where(title: %w[b c]))), titles(Post.active.merge(Post.where(status: :draft)))].inspect
    out << ["negated", titles(Post.where.not(title: "a").merge(Post.where(title: "a"))), titles(Post.where(title: "a").merge(Post.where.not(title: "a")))].inspect
    out << ["SQL stays", titles(Post.where("title = 'a'").merge(Post.where(title: "b"))), titles(Post.where(title: "a").merge(Post.where("title = 'b'")))].inspect
    out << ["nil and none", titles(Post.where(author_id: nil).merge(Post.where(author_id: ann.id))), Post.where(id: []).merge(Post.where(id: a.id)).count, Post.none.merge(Post.where(id: a.id)).count, Post.where(id: a.id).merge(Post.where(id: [])).count, Post.where(id: a.id).merge(Post.none).count].inspect
    out << ["an empty list", titles(Post.where(id: []).merge(Post.where(id: a.id)).to_a), Post.where(id: []).merge(Post.where(title: "a")).to_a, Post.none.merge(Post.where(id: a.id)).to_a].inspect
    out << ["another's empty list", Post.joins(:author).where(authors: { id: [] }).merge(Post.where(id: a.id)).count, Post.joins(:author).where(authors: { id: [] }).merge(Post.where(id: a.id)).to_a].inspect
    out << ["a Set beside other text", Post.where("title <> 'é' AND title IN (?)", Set.new(%w[a b])).count].inspect
    out << ["another table", titles(Post.joins(:author).where(title: "a").merge(Author.where(name: "ann"))), titles(Post.joins(:author).where(id: b.id).merge(Author.where(id: bob.id))), titles(Post.joins(:author).where(authors: { id: ann.id }).merge(Post.where(id: a.id)))].inspect
    out << ["association", titles(ann.posts.merge(Post.where(title: "c"))), titles(ann.posts.merge(Post.by_title)), titles(ann.posts.where(title: "a").merge(Post.titled("c")))].inspect
    out << ["enum", titles(Post.draft.merge(Post.live)), titles(Post.live.merge(Post.where(status: "draft")))].inspect
    out << ["twice", titles(Post.titled("a").merge(Post.titled("b")).merge(Post.titled("c"))), Post.titled("a").merge(Post.titled("a")).count].inspect
    out << ["receiver kept", titles(Post.titled("a").tap { |r| r.merge(Post.titled("b")).to_a })].inspect
    out << ["built", Post.where(title: "a", active: false).merge(Post.where(title: "z")).new.then { |p| [p.title, p.active] }].inspect
    out << ["order and limit", Post.order(:id).limit(1).merge(Post.where(title: %w[b c]).order(id: :desc).limit(2)).map(&:title)].inspect
    out << ["exists", Post.exists?(["title = ?", "b"]), Post.active.exists?(["title = ?", "c"]), Post.where(title: "a").exists?(["title = ?", "a"]), Post.exists?(["title = :t", { t: "c" }])].inspect
    out << ["include", Post.order(:id).limit(2).include?(c), Post.order(:id).offset(1).include?(a), Post.order(:id).limit(2).include?(a), Post.where(title: "a").include?(a)].inspect
    out
  end
end
"##;

pub const SCRIPT: &str = "puts Probe.run\n";

pub const ANSWERS: &str = r##"["the later wins", ["b"], ["c"]]
["a list", ["c"], ["b", "c"]]
["others stay", ["b"], ["a"]]
["negated", ["a"], ["b", "c"]]
["SQL stays", [], []]
["nil and none", ["a", "c"], 1, 0, 0, 0]
["an empty list", ["a"], [], []]
["another's empty list", 0, []]
["a Set beside other text", 2]
["another table", ["a"], ["b"], ["a"]]
["association", ["c"], ["a", "c"], ["c"]]
["enum", ["b"], ["a", "c"]]
["twice", ["c"], 1]
["receiver kept", ["a"]]
["built", ["z", false]]
["order and limit", ["b", "c"]]
["exists", true, false, true, true]
["include", false, false, true, true]
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/post.rb", POST)
        .write("app/models/author.rb", AUTHOR)
        .write("app/models/probe.rb", PROBE)
}
