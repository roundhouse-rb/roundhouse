//! `has_and_belongs_to_many`, read and written from both sides over a join table with no key of its own. Nothing defined its
//! reader or writers. The expected values are Active Record 8.1.4's.

use super::emit_and_run;

const SCHEMA: &str = r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "posts", force: :cascade do |t|
    t.string "name"
  end
  create_table "tags", force: :cascade do |t|
    t.string "name"
  end
  create_table "posts_tags", id: false, force: :cascade do |t|
    t.integer "post_id"
    t.integer "tag_id"
  end
end
"##;

const POST: &str = r##"class Post < ApplicationRecord
  has_and_belongs_to_many :tags
  has_and_belongs_to_many :a_tags, -> { where(name: "a") }, class_name: "Tag", join_table: "posts_tags"

  def destroy_tag(tag)
    tags.destroy(tag)
    [reload.tags.size, Tag.count]
  end

  def drop_a_tags
    self.a_tags = []
    reload.tags.map(&:name)
  end

  def destroy_tags
    tags.destroy_all
    [reload.tags.size, Tag.count]
  end

  def add(tag)
    tags << tag
    [tags.map(&:id).sort, reload.tags.size]
  end

  def remove(tag)
    tags.delete(tag)
    [tags.to_a.size, reload.tags.size, Tag.count]
  end

  def clear_tags
    tags.clear
    [reload.tags.size, Tag.count]
  end

  def retag(list)
    self.tags = list
    reload.tags.map(&:id)
  end

  def retag_ids(ids)
    update!(tag_ids: ids)
    reload.tags.map(&:id).sort
  end

  def make_tag(name)
    tags.create!(name: name)
    reload.tags.map(&:name).sort
  end

  def self.with_tag(name) = joins(:tags).where(tags: { name: name }).pluck(:id)

  def self.tag_names = includes(:tags).order(:id).map { |post| post.tags.map(&:name) }
end
"##;

const TAG: &str = r##"class Tag < ApplicationRecord
  has_and_belongs_to_many :posts
end
"##;

pub const SCRIPT: &str = r##"def fresh
  Post.find_each { |post| post.destroy }
  Tag.delete_all
  Tag.create!(id: 1, name: "a")
  Tag.create!(id: 2, name: "b")
  post = Post.create!(id: 1, name: "P")
  Post.create!(id: 2, name: "Q")
  post.retag([Tag.find(1)])
  Post.find(1)
end

def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end

same "add", fresh.add(Tag.find(2)), [[1, 2], 2]
same "remove", fresh.remove(Tag.find(1)), [0, 0, 2]
same "clear", fresh.clear_tags, [0, 2]
same "assign", fresh.retag([Tag.find(2)]), [2]
same "assign ids", fresh.retag_ids(["1", "2", ""]), [1, 2]
same "create", fresh.make_tag("c"), ["a", "c"]
fresh
same "joins", Post.with_tag("a"), [1]
same "includes", Post.tag_names, [["a"], []]
same "the other side", Tag.find(1).posts.map(&:id), [1]
Post.find(1).destroy
same "destroyed with its owner", Tag.find(1).posts.count, 0
same "destroy", fresh.destroy_tag(Tag.find(1)), [0, 2]
same "destroy_all", fresh.destroy_tags, [0, 2]
fresh.add(Tag.find(2))
same "scoped", Post.find(1).a_tags.map(&:name), ["a"]
same "a scoped replacement", Post.find(1).drop_a_tags, ["b"]
puts "habtm passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n  before_save { self.name = name.strip }\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/post.rb", POST)
        .write("app/models/tag.rb", TAG)
}
