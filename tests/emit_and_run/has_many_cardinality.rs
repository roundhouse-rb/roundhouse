//! `size`, `empty?` and `any?` on a has_many answer as Rails' CollectionAssociation does: from the loaded target
//! when there is one, else with one COUNT (`size`) or one `SELECT 1 … LIMIT 1` (`empty?`, `any?`), never by
//! loading the rows; a new owner answers from what it holds, with no query. The probe's values and query counts
//! are ActiveRecord 8.1's answers for the same calls.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/author.rb", r##"class Author < ApplicationRecord
  has_many :posts
end
"##)
        .write("app/models/board.rb", r##"class Board < ApplicationRecord
  has_many :posts
end
"##)
        .write("app/models/post.rb", r##"class Post < ApplicationRecord
  belongs_to :author, optional: true
  belongs_to :board, optional: true

  # The owner a bareword: this post's `author` reader.
  def author_post_count
    author.posts.size
  end
end
"##)
        .write("app/models/shelf.rb", r##"class Shelf < ApplicationRecord
  has_many :books
end
"##)
        .write("app/models/book.rb", r##"class Book < ApplicationRecord
  belongs_to :shelf
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.size_of(author)
    author.posts.size
  end

  def self.empty_of(author)
    author.posts.empty?
  end

  def self.any_of(author)
    author.posts.any?
  end

  def self.preloaded(id)
    Author.includes(:posts).find(id)
  end

  # A shelf holding one built book it has not saved: Rails counts the saved rows and the unsaved one.
  def self.shelf_with_built_book(id)
    shelf = Shelf.find(id)
    shelf.books.build(title: "draft")
    shelf
  end

  # The same, its saved books loaded first: Rails answers from the target, which holds both, with no query.
  def self.loaded_shelf_with_built_book(id)
    shelf = Shelf.includes(:books).find(id)
    shelf.books.build(title: "draft")
    shelf
  end

  def self.preloaded_shelf(id)
    Shelf.includes(:books).find(id)
  end

  def self.shelf_size(shelf)
    shelf.books.size
  end

  def self.shelf_empty(shelf)
    shelf.books.empty?
  end

  # A new desk handed its pens through the collection writer: Rails answers from that target, with no query.
  def self.assigned_desk
    desk = Desk.new(name: "d")
    desk.pens = [Pen.new(color: "red")]
    desk
  end

  def self.desk_cardinality(desk)
    [desk.pens.size, desk.pens.empty?, desk.pens.any?]
  end

  # A query as the owner: Rails runs it once.
  def self.first_size
    Author.first.posts.size
  end

  def self.basket_size
    basket = Basket.new
    basket.posts.size
  end

  # Two owners of different models, each read once, behind the same association name in one method.
  def self.two_owners
    [Author.first.posts.size, Board.first.posts.size]
  end

  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  # The answers alone, for the Spinel twin: no query log or allocation count there.
  def self.spinel_run
    a = Author.create!(name: "a")
    3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
    board = Board.create!(name: "b")
    Post.create!(title: "pinned", board_id: board.id)
    check("unloaded size", size_of(Author.find(a.id)) == 3)
    check("unloaded empty?", empty_of(Author.find(a.id)) == false)
    check("unloaded any?", any_of(Author.find(a.id)) == true)
    loaded = preloaded(a.id)
    check("preloaded", size_of(loaded) == 3 && empty_of(loaded) == false && any_of(loaded) == true)
    check("new owner", size_of(Author.new) == 0 && empty_of(Author.new) == true && any_of(Author.new) == false)
    check("query owner", first_size == 3)
    check("two owners", two_owners == [3, 1])
    shelf = Shelf.create!(name: "s")
    Book.create!(title: "one", shelf_id: shelf.id)
    check("held", shelf_size(shelf_with_built_book(shelf.id)) == 2)
    user = User.create!(name: "u")
    account = Account.create!(user_id: user.id)
    Project.create!(name: "p", account_id: account.id)
    check("has_one owner", User.find(user.id).project_count == 1)
  end

  # A member counted under another club's default scope on the key: Rails' association condition stands in for it.
  def self.scoped_members(chess_id, rowing_id)
    Current.club = Club.find(rowing_id)
    chess = Club.find(chess_id)
    answer = [chess.members.size, chess.members.empty?, chess.members.any?]
    Current.club = nil
    answer
  end
end
"##)
        .write("app/models/current.rb", r##"class Current < ActiveSupport::CurrentAttributes
  attribute :club #: Club
end
"##)
        .write("app/models/club.rb", r##"class Club < ApplicationRecord
  has_many :members
end
"##)
        .write("app/models/member.rb", r##"class Member < ApplicationRecord
  belongs_to :club, optional: true
  default_scope { where(club_id: Current.club.id) if Current.club }
end
"##)
        .write("app/models/user.rb", r##"class User < ApplicationRecord
  has_one :account

  # The owner a has_one reader, which reads its row on every call: Rails reads it once.
  def project_count
    account.projects.size
  end
end
"##)
        .write("app/models/account.rb", r##"class Account < ApplicationRecord
  belongs_to :user
  has_many :projects
end
"##)
        .write("app/models/project.rb", r##"class Project < ApplicationRecord
  belongs_to :account
end
"##)
        .write("app/models/basket.rb", r##"class Basket
  def posts
    [1, 2]
  end
end
"##)
        .write("app/models/desk.rb", r##"class Desk < ApplicationRecord
  has_many :pens
end
"##)
        .write("app/models/pen.rb", r##"class Pen < ApplicationRecord
  belongs_to :desk, optional: true
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "authors", force: :cascade do |t|
    t.string "name"
  end
  create_table "posts", force: :cascade do |t|
    t.string "title"
    t.integer "author_id"
    t.integer "board_id"
  end
  create_table "boards", force: :cascade do |t|
    t.string "name"
  end
  create_table "shelves", force: :cascade do |t|
    t.string "name"
  end
  create_table "books", force: :cascade do |t|
    t.string "title"
    t.integer "shelf_id", null: false
  end
  create_table "desks", force: :cascade do |t|
    t.string "name"
  end
  create_table "pens", force: :cascade do |t|
    t.string "color"
    t.integer "desk_id"
  end
  create_table "clubs", force: :cascade do |t|
    t.string "name"
  end
  create_table "members", force: :cascade do |t|
    t.string "name"
    t.integer "club_id"
  end
  create_table "users", force: :cascade do |t|
    t.string "name"
  end
  create_table "accounts", force: :cascade do |t|
    t.integer "user_id"
  end
  create_table "projects", force: :cascade do |t|
    t.string "name"
    t.integer "account_id"
  end
end
"##)
}

const SCRIPT: &str = r##"
def queries
  answer = nil
  log = Db.capture_sql { answer = yield }
  [answer, log]
end

def expect(label, got, want)
  raise "#{label}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end

a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
Post.create!(title: "orphan")
blank = Author.create!(name: "b")

# Not loaded: one COUNT, one existence probe each; no row is read.
owner = Author.find(a.id)
size, log = queries { Probe.size_of(owner) }
expect("unloaded size", size, 3)
expect("unloaded size queries", log.length, 1)
raise "unloaded size reads the rows: #{log.inspect}" unless log[0].include?("COUNT(")
[[:empty_of, false], [:any_of, true]].each do |name, want|
  owner = Author.find(a.id)
  got, log = queries { Probe.public_send(name, owner) }
  expect("unloaded #{name}", got, want)
  expect("unloaded #{name} queries", log.length, 1)
  raise "unloaded #{name} reads the rows: #{log.inspect}" if log[0].include?("title")
  raise "unloaded #{name} counts where Rails probes one row: #{log.inspect}" unless log[0].include?("LIMIT 1") && !log[0].include?("COUNT(")
end
[[:size_of, 0], [:empty_of, true], [:any_of, false]].each do |name, want|
  owner = Author.find(blank.id)
  got, log = queries { Probe.public_send(name, owner) }
  expect("no rows: #{name}", got, want)
  expect("no rows: #{name} queries", log.length, 1)
end

# Loaded by includes: the target answers, with no query.
loaded = Probe.preloaded(a.id)
got, log = queries { [Probe.size_of(loaded), Probe.empty_of(loaded), Probe.any_of(loaded)] }
expect("preloaded answers", got, [3, false, true])
expect("preloaded queries", log, [])
# ...and with no relation built for them: the target answers.
before = GC.stat(:total_allocated_objects)
10.times { Probe.size_of(loaded); Probe.empty_of(loaded); Probe.any_of(loaded) }
built = (GC.stat(:total_allocated_objects) - before) / 30.0
raise "a loaded target's size builds #{built} objects per call" if built > 5

# A query as the owner runs once; an object that is no model answers from its own Array.
got, log = queries { Probe.first_size }
expect("query owner answers", got, 3)
expect("query owner queries", log.length, 2)
raise "query owner reads the rows: #{log.inspect}" unless log[1].include?("COUNT(")
expect("plain object", Probe.basket_size, 2)
board = Board.create!(name: "b")
Post.create!(title: "pinned", board_id: board.id)
got, log = queries { Probe.two_owners }
expect("two owners", got, [3, 1])
expect("two owners queries", log.length, 4)
# A has_one reader as the owner: its row read once, and one COUNT.
user = User.create!(name: "u")
account = Account.create!(user_id: user.id)
2.times { |i| Project.create!(name: "p#{i}", account_id: account.id) }
user = User.find(user.id)
got, log = queries { user.project_count }
expect("has_one owner answers", got, 2)
expect("has_one owner queries", log.length, 2)
raise "has_one owner reads the rows: #{log.inspect}" unless log[1].include?("COUNT(")
# Under another club's default scope on the key, the association's own key stands in for it.
chess = Club.create!(name: "chess")
rowing = Club.create!(name: "rowing")
Member.create!(name: "ada", club_id: chess.id)
Member.create!(name: "bo", club_id: rowing.id)
expect("default scope on the key", Probe.scoped_members(chess.id, rowing.id), [1, false, true])
# A bareword owner (a belongs_to reader): its record read once, and one COUNT.
post = Post.where(author_id: a.id).first
got, log = queries { post.author_post_count }
expect("bareword owner answers", got, 3)
expect("bareword owner queries", log.length, 2)
raise "bareword owner reads the rows: #{log.inspect}" unless log[1].include?("COUNT(")

# A new owner holds nothing yet: 0 / true / false, with no query (the orphan post's NULL key is not its).
got, log = queries { [Probe.size_of(Author.new), Probe.empty_of(Author.new), Probe.any_of(Author.new)] }
expect("new owner answers", got, [0, true, false])
expect("new owner queries", log, [])
# ...unless it already has its key: then Rails reads the table for it.
expect("new owner with its key", [Probe.size_of(Author.new(id: a.id)), Probe.any_of(Author.new(id: a.id))], [3, true])

# Saved rows plus the one built and not saved.
shelf = Shelf.create!(name: "s")
Book.create!(title: "one", shelf_id: shelf.id)
held = Probe.shelf_with_built_book(shelf.id)
got, log = queries { Probe.shelf_size(held) }
expect("held size", got, 2)
expect("held size queries", log.length, 1)
expect("held empty?", Probe.shelf_empty(held), false)
loaded_held = Probe.loaded_shelf_with_built_book(shelf.id)
got, log = queries { [Probe.shelf_size(loaded_held), Probe.shelf_empty(loaded_held)] }
expect("loaded and held answers", got, [2, false])
expect("loaded and held queries", log, [])
loaded_shelf = Probe.preloaded_shelf(shelf.id)
before = GC.stat(:total_allocated_objects)
10.times { Probe.shelf_size(loaded_shelf) }
built = (GC.stat(:total_allocated_objects) - before) / 10.0
raise "a loaded target holding nothing builds #{built} objects per size" if built > 5

# A new owner given its collection by the writer: its target answers, with no query.
Pen.create!(color: "orphan")
desk = Probe.assigned_desk
got, log = queries { Probe.desk_cardinality(desk) }
expect("assigned new owner answers", got, [1, false, true])
expect("assigned new owner queries", log, [])
puts "has_many cardinality passed"
"##;

#[test]
fn has_many_size_empty_and_any_answer_as_rails_does() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("has_many cardinality passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn has_many_size_empty_and_any_answer_as_rails_does_on_spinel() {
    let run = app().run_spinel_with_db("Probe.spinel_run\nputs \"has_many cardinality passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("has_many cardinality passed"), "{}", run.stdout);
}
