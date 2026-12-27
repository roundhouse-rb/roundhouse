//! `def stat = super || build_stat` over a `has_one` or a `belongs_to`: the model's own reader is the one called, and its
//! `super` the association. The definition was dropped, with a report. The answers are Rails 8.1.4's.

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
  has_one :stat
  belongs_to :author, optional: true
  belongs_to :editor, class_name: "Author", foreign_key: :author_id, optional: true

  def stat
    super || build_stat
  end

  def author
    super || Author.anonymous
  end

  def editor
    if author_id.nil?
      Author.new(name: "nobody")
    else
      super
    end
  end
end
"##;

const STAT: &str = r##"class Stat < ApplicationRecord
  belongs_to :post
end
"##;

const AUTHOR: &str = r##"class Author < ApplicationRecord
  def self.anonymous = new(name: "anon")
end
"##;

const PROBE: &str = r##"class Probe
  def self.run
    out = []
    post = Post.create!(title: "p")
    out << [post.stat.new_record?, post.stat.count, post.stat.post_id == post.id, post.stat.equal?(post.stat)].inspect
    out << [Stat.count, Post.find(post.id).stat.new_record?].inspect
    post.stat.count = 4
    post.save!
    out << [Stat.count, Stat.first&.count].inspect
    Stat.create!(post_id: post.id, count: 3) if Stat.count == 0
    out << Post.find(post.id).stat.count.inspect
    out << [Post.new.author.name, Post.new(author: Author.new(name: "ann")).author.name, Post.new.editor.name].inspect
    bob = Author.create!(name: "bob")
    held = Post.create!(title: "x", author: bob)
    out << [held.author.name, Post.find(held.id).author.name, Post.find(held.id).editor.name, Post.find(held.id).author == bob].inspect
    out << Post.includes(:author, :stat).order(:id).map { |p| [p.author.name, p.stat.count] }.inspect
    out << Post.joins(:author).where(authors: { name: "bob" }).count.inspect
    held.author = nil
    out << [held.author.name, held.valid?, held.author_id].inspect
    out << [held.saved_change_to_id?, Post.find(held.id).saved_change_to_id?].inspect
    out << [held.saved_change_to_id?(from: nil), held.id_previously_changed?(from: nil), held.saved_change_to_id?(from: 5), held.id_previously_was].inspect
    held.save!
    out << held.saved_change_to_id?.inspect
    out << [held.saved_change_to_id?(from: nil), held.id_previously_was == held.id].inspect
    out
  end
end
"##;

pub const SCRIPT: &str = "puts Probe.run\n";

pub const ANSWERS: &str = r##"[true, 0, true, true]
[0, true]
[1, 4]
4
["anon", "ann", "nobody"]
["bob", "bob", "bob", true]
[["anon", 4], ["bob", 0]]
1
["anon", true, nil]
[true, false]
[true, true, false, nil]
false
[false, true]
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/post.rb", POST)
        .write("app/models/stat.rb", STAT)
        .write("app/models/author.rb", AUTHOR)
        .write("app/models/probe.rb", PROBE)
}
