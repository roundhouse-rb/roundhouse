//! `joins` over an association named twice, over its own table and over a scoped one, and a stored inquirer beside an
//! app's own predicate. The answers are Rails 8.1.4.1's.

use super::emit_and_run::real_blog;

const TABLES: &str = r####"  create_table "nodes", force: :cascade do |t|
    t.integer "parent_id"
    t.string "name"
    t.boolean "active", default: true
  end

  create_table "authors", force: :cascade do |t|
    t.string "name"
    t.boolean "active", default: true
  end

  create_table "posts", force: :cascade do |t|
    t.integer "author_id"
  end

  create_table "replies", force: :cascade do |t|
    t.integer "post_id"
    t.integer "author_id"
  end

  create_table "tickets", force: :cascade do |t|
    t.string "title"
  end

  create_table "articles""####;

const NODE: &str = r####"class Node < ApplicationRecord
  belongs_to :parent, class_name: "Node", optional: true
  has_many :kids, class_name: "Node", foreign_key: :parent_id
  has_many :active_kids, -> { where(active: true) }, class_name: "Node", foreign_key: :parent_id
end
"####;

const POST: &str = r####"class Post < ApplicationRecord
  belongs_to :author, optional: true
  has_many :replies

  def hand_to(someone)
    update!(author: someone)
  end
end
"####;

const ASKS: &str = r####"class Asks
  def self.joined
    [
      Post.joins(:replies, :replies).count,
      Post.joins(:replies, replies: :author).count,
      Post.joins(:replies).joins(:replies).count,
      Post.left_joins(:replies, :replies).count
    ]
  end

  def self.own_table
    [
      Node.joins(:active_kids).pluck(:name),
      Node.joins(:kids).order(:id).pluck(:name),
      Node.joins(:parent).order(:id).pluck(:name),
      Node.joins(parent: :parent).pluck(:name)
    ]
  end

  def self.on_the_other_side
    [
      Node.joins(:parent).where(parent: { name: "root" }).pluck(:name),
      Node.joins(:parent).where(name: "kid").pluck(:name),
      Node.joins(:kids).where(kids: { name: "grand" }).pluck(:name),
      Node.left_joins(:parent).where(parent: { id: nil }).pluck(:name)
    ]
  end

  def self.reassigned
    state = "ready".inquiry
    state = Letter.new
    state.ready?
  end

  def self.out_of_scope
    Post.includes(:author).joins("INNER JOIN authors ON authors.id = posts.author_id").order(:id).map { |post| post.author&.name }
  end

  def self.inquired
    state = "ready".inquiry
    [state.ready?, state.other?]
  end

  def self.virtual
    ticket = Ticket.create!(title: "t")
    ticket.update!(author: "me")
    ticket.author
  end
end
"####;

const SCRIPT: &str = r####"Author.create!(id: 1, name: "on")
Author.create!(id: 2, name: "off", active: false)
Author.create!(id: 3, name: "third")
Post.create!(id: 1, author_id: 1)
Post.create!(id: 2, author_id: 2)
Reply.create!(post_id: 1, author_id: 1)
Reply.create!(post_id: 1, author_id: 3)
Node.create!(id: 1, name: "root")
Node.create!(id: 2, name: "kid", parent_id: 1, active: false)
Node.create!(id: 3, name: "grand", parent_id: 2)

raise Asks.joined.inspect unless Asks.joined == [2, 2, 2, 3]
raise Asks.own_table.inspect unless Asks.own_table == [["kid"], ["root", "kid"], ["kid", "grand"], ["grand"]]
raise Asks.on_the_other_side.inspect unless Asks.on_the_other_side == [["kid"], ["kid"], ["kid"], ["root"]]
raise Asks.reassigned.inspect unless Asks.reassigned == true
raise Asks.out_of_scope.inspect unless Asks.out_of_scope == ["on", nil]
raise Asks.inquired.inspect unless Asks.inquired == [true, false]
raise Asks.virtual.inspect unless Asks.virtual == "me"
post = Post.find(1)
post.hand_to(Author.find(3))
raise "handed to #{post.reload.author_id}" unless post.reload.author_id == 3
puts "JOINS_OK"
"####;

#[test]
fn an_association_is_joined_once_and_under_its_own_name() {
    let run = real_blog()
        .edit("db/schema.rb", "  create_table \"articles\"", TABLES)
        .write("app/models/node.rb", NODE)
        .write("app/models/author.rb", "class Author < ApplicationRecord\n  default_scope { where(active: true) }\nend\n")
        .write("app/models/post.rb", POST)
        .write("app/models/reply.rb", "class Reply < ApplicationRecord\n  belongs_to :post\n  belongs_to :author, optional: true\nend\n")
        .write("app/models/ticket.rb", "class Ticket < ApplicationRecord\n  attr_accessor :author\nend\n")
        .write("app/models/letter.rb", "class Letter\n  def ready?\n    true\n  end\nend\n")
        .write("app/models/asks.rb", ASKS)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("JOINS_OK"), "{}", run.stdout);
}
