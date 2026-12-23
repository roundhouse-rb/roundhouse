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

# Objects one call allocates, past the first calls' own.
def objects
  10.times { yield }
  before = GC.stat(:total_allocated_objects)
  100.times { yield }
  (GC.stat(:total_allocated_objects) - before) / 100.0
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
built = objects { Probe.size_of(loaded) } - objects { loaded.posts.size }
raise "a loaded target's size builds #{built} objects more than its reader" if built > 2

# A query as the owner runs once.
got, log = queries { Probe.first_size }
expect("query owner answers", got, 3)
expect("query owner queries", log.length, 2)
raise "query owner reads the rows: #{log.inspect}" unless log[1].include?("COUNT(")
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
built = objects { Probe.shelf_size(loaded_shelf) } - objects { loaded_shelf.books.size }
raise "a loaded target holding nothing builds #{built} objects more than its reader" if built > 2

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

/// `app()` with one more `Probe` method, and what the script prints.
fn probed(method: &str) -> emit_and_run::Overlay {
    app().edit("app/models/probe.rb", "module Probe\n", &format!("module Probe\n{method}\n"))
}

/// Only the three calls change: what a method asks of the same collection beside them is answered by the reader's
/// Array, as before, loaded records and built ones included. `any?` with a pattern is that Array's in any method.
#[test]
fn the_calls_beside_a_has_many_size_keep_the_reader_s_array() {
    probed(
        r##"  def self.beside(author)
    [author.posts.size, author.posts.any?(Post), author.posts.any?(Board), author.posts.first(2).length]
  end

  def self.beside_each(id)
    [beside(Author.find(id)), beside(preloaded(id))]
  end

  def self.beside_held(shelf)
    [shelf.books.size, shelf.books.last(1).map(&:title), shelf.books.first(9).length]
  end

  def self.beside_a_query(author)
    [author.posts.where(title: "p0").count, author.posts.any?(Post), author.posts.any?(Board)]
  end
"##,
    )
    .run_ruby(
        r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
shelf = Shelf.create!(name: "s")
Book.create!(title: "one", shelf_id: shelf.id)
got = []
log = Db.capture_sql { got = Probe.beside_each(a.id) }
raise "size is not counted: #{log.inspect}" unless log.count { |sql| sql.include?("COUNT(") } == 1
got += [Probe.beside_held(Probe.shelf_with_built_book(shelf.id)), Probe.beside_a_query(Author.find(a.id))]
want = [[3, true, false, 2], [3, true, false, 2], [2, ["draft"], 2], [1, true, false]]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
"##,
    )
    .assert_passes();
}

/// A record read as an `Author` may be a subclass's (`Editor`, its body `body`), whose own `posts` is the reader Rails
/// counts, loaded or not.
fn own_reader(body: &str) {
    own_reader_in(with_editor(body));
}

fn with_editor(body: &str) -> emit_and_run::Overlay {
    probed(READ_AS_AUTHOR).write("app/models/editor.rb", &format!("class Editor < Author\n{body}end\n"))
}

const CURATED: &str = "module Curated\n  def posts\n    super.reject { |post| post.title == \"draft\" }\n  end\nend\n";

const READ_AS_AUTHOR: &str = r##"  def self.read_as_author(id)
    [Author.find(id), Author.includes(:posts).find(id)].map do |author|
      [author.posts.size, author.posts.empty?, author.posts.any?]
    end
  end
"##;

/// What Ruby asks a record as the program runs, Spinel is told by the text alone: the reader has to be kept there too.
const KEPT: &str = r##"
asked = File.read("app/models/probe.rb")[/def self\.(read_as_author|given).*?^  end/m]
raise "the reader is passed over:\n#{asked}" if asked.include?("posts_loaded?")
"##;

fn own_reader_in(app: emit_and_run::Overlay) {
    app.edit("db/schema.rb", "create_table \"authors\", force: :cascade do |t|\n", "create_table \"authors\", force: :cascade do |t|\n    t.string \"type\"\n")
        .run_ruby(&format!(
            "{}{KEPT}",
            r##"editor = Editor.create!(name: "e")
Post.create!(title: "draft", author_id: editor.id)
got = Probe.read_as_author(editor.id)
Post.create!(title: "out", author_id: editor.id)
got += Probe.read_as_author(editor.id)
want = [[0, true, false]] * 2 + [[1, false, true]] * 2
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
"##,
        ))
        .assert_passes();
}

#[test]
fn a_subclass_s_own_reader_is_the_one_counted() {
    own_reader("  def posts\n    super.reject { |post| post.title == \"draft\" }\n  end\n");
    own_reader("  if true\n    def posts\n      super.reject { |post| post.title == \"draft\" }\n    end\n  end\n");
}

#[test]
fn a_reader_a_subclass_defines_by_a_call_is_the_one_counted() {
    for call in ["define_method(:posts)", "define_method(\"posts\")", "self.define_method(:posts)"] {
        own_reader(&format!("  {call} {{ super().reject {{ |post| post.title == \"draft\" }} }}\n"));
    }
    own_reader("  class_eval { define_method(:posts) { super().reject { |post| post.title == \"draft\" } } }\n");
}

#[test]
fn a_reader_that_names_another_method_is_the_one_counted() {
    for call in ["alias posts shown", "alias_method :posts, :shown", "delegate :posts, to: :curation"] {
        own_reader(&format!(
            "  def shown\n    Post.where(author_id: id).to_a.reject {{ |post| post.title == \"draft\" }}\n  end\n\n  def curation\n    Struct.new(:posts).new(shown)\n  end\n  {call}\n"
        ));
    }
}

#[test]
fn a_module_s_reader_in_a_subclass_is_the_one_counted() {
    for mixin in ["include", "prepend"] {
        own_reader_in(with_editor(&format!("  {mixin} Curated\n")).write("app/models/concerns/curated.rb", CURATED));
    }
}

/// A class can define the reader under a name it computes, in a macro of its own, of a class above it or of a module: a
/// record of it answers from its class's method, so only the app's text tells.
#[test]
fn a_reader_a_class_defines_under_a_computed_name_is_the_one_counted() {
    const HIDDEN: &str = "{ super().reject { |post| post.title == \"draft\" } }";
    own_reader(&format!("  %w[posts].each {{ |name| define_method(name) {HIDDEN} }}\n"));
    own_reader(&format!("  %w[post].each {{ |name| define_method(\"#{{name}}s\") {HIDDEN} }}\n"));
    let hide = format!("  def self.hide(name)\n    define_method(name) {HIDDEN}\n  end\n");
    own_reader(&format!("{hide}  hide :posts\n"));
    let hidden = || with_editor("  hide :posts\n");
    own_reader_in(hidden().write("app/models/application_record.rb", &format!("class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n\n{hide}end\n")));
    own_reader_in(hidden().write("app/models/author.rb", &format!("class Author < ApplicationRecord\n  has_many :posts\n\n{hide}end\n")));
    own_reader_in(with_editor("  extend Hides\n  hide :posts\n").write("app/models/concerns/hides.rb", &format!("module Hides\n{}end\n", hide.replace("self.", ""))));
}

/// A class can be given the reader by code outside it, as the program runs. On the class that declares the association it
/// takes the reader's place, so a record finds its class's own method and only the app's text tells.
#[test]
fn a_reader_a_class_is_given_from_outside_is_the_one_counted() {
    for given in [
        "Editor.define_method(name) { [] }",
        "Editor.public_send(given, name) { [] }",
        "Editor.method(:define_method).call(name) { [] }",
        "Author.define_method(name) { [] }",
        "Author.send(:define_method, name) { [] }",
        "Author.__send__(:define_method, name) { [] }",
        "Author.public_send(:define_method, name) { [] }",
        "Author.class_eval { define_method(name) { [] } }",
        "Author.class_eval \"def posts = []\"",
        "Author.module_eval \"def #{name} = []\"",
        "Author.instance_eval \"define_method(:posts) { [] }\"",
        "code = \"def \" + name.to_s + \" = []\"\n    Author.class_eval(code)",
        "Author.hide(name) # its own",
        "Author.hide(name) # of the class above",
        "Author.hide(name) # of a module",
    ] {
        const HIDE: &str = "(name)\n    define_method(name) { [] }\n  end\n";
        let app = probed("  def self.given(id)\n    Giver.give(:posts)\n    author = Author.find(id)\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n")
            .write("app/models/giver.rb", &format!("class Giver\n  def self.give(name)\n    given = %w[define method].join(\"_\")\n    {given}\n  end\nend\n"))
            .write("app/models/editor.rb", "class Editor < Author\nend\n")
            .edit("db/schema.rb", "create_table \"authors\", force: :cascade do |t|\n", "create_table \"authors\", force: :cascade do |t|\n    t.string \"type\"\n");
        let app = match given.split_once("# ") {
            Some((_, "its own")) => app.write("app/models/author.rb", &format!("class Author < ApplicationRecord\n  has_many :posts\n\n  def self.hide{HIDE}end\n")),
            Some((_, "of the class above")) => app.write("app/models/application_record.rb", &format!("class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n\n  def self.hide{HIDE}end\n")),
            Some((_, "of a module")) => app
                .write("app/models/concerns/hides.rb", &format!("module Hides\n  def hide{HIDE}end\n"))
                .write("app/models/author.rb", "class Author < ApplicationRecord\n  extend Hides\n  has_many :posts\nend\n"),
            _ => app,
        };
        app.run_ruby(
            r##"e = Editor.create!(name: "e")
Post.create!(title: "p", author_id: e.id)
got = Probe.given(e.id)
raise "#{got.inspect}, Rails [0, true, false]" unless got == [0, true, false]
"##,
        )
        .assert_passes();
    }
}

/// A method of a model below the one that declares the association, or of an abstract one that does, asks the reader its
/// records inherit: that one is counted.
#[test]
fn a_reader_a_model_inherits_is_counted() {
    const THREE: &str = "  def three = [posts.size, posts.empty?, posts.any?]\n";
    for (poster, author, editor) in [
        ("", "class Author < ApplicationRecord\n  has_many :posts\nend\n", THREE),
        (THREE, "class Author < Poster\nend\n", ""),
    ] {
        app()
            .write("app/models/poster.rb", &format!("class Poster < ApplicationRecord\n  self.abstract_class = true\n  has_many :posts, foreign_key: :author_id\n{poster}end\n"))
            .write("app/models/author.rb", author)
            .write("app/models/editor.rb", &format!("class Editor < Author\n{editor}end\n"))
            .edit("db/schema.rb", "create_table \"authors\", force: :cascade do |t|\n", "create_table \"authors\", force: :cascade do |t|\n    t.string \"type\"\n")
            .run_ruby(
                r##"e = Editor.create!(name: "e")
2.times { |i| Post.create!(title: "p#{i}", author_id: e.id) }
e = Editor.find(e.id)
got = nil
log = Db.capture_sql { got = e.three }
raise "#{got.inspect}, Rails [2, false, true]" unless got == [2, false, true]
raise "size is not counted: #{log.inspect}" unless log.count { |sql| sql.include?("COUNT(") } == 1
"##,
            )
            .assert_passes();
    }
}

/// The text an eval is given can hold the reader, written whole or around an interpolation.
#[test]
fn a_reader_in_the_text_of_an_eval_is_the_one_counted() {
    for eval in ["class_eval", "module_eval"] {
        own_reader(&format!("  {eval} \"def posts = super.reject {{ |post| post.title == 'draft' }}\"\n"));
    }
    own_reader("  HIDDEN = \"draft\"\n  class_eval <<~RUBY\n    def posts\n      super.reject { |post| post.title == \"#{HIDDEN}\" }\n    end\n  RUBY\n");
}

/// One record can be given a reader of its own.
#[test]
fn a_reader_a_record_is_given_is_the_one_counted() {
    for given in [
        "author.define_singleton_method(:posts) { [] }",
        "author.instance_eval \"def posts = []\"",
        "eval(\"def author.posts = []\")",
        "author.singleton_class.send(:define_method, :posts) { [] }",
        "author.singleton_class.__send__(:define_method, :posts) { [] }",
        "author.singleton_class.public_send(:define_method, :posts) { [] }",
        "given = %w[define singleton method].join(\"_\")\n    author.public_send(given, :posts) { [] }",
        "given = %w[define singleton method].join(\"_\")\n    author.method(given).call(:posts) { [] }",
    ] {
        probed(&format!("  def self.given(id)\n    author = Author.find(id)\n    {given}\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n"))
            .run_ruby(
                r##"a = Author.create!(name: "a")
Post.create!(title: "p", author_id: a.id)
got = Probe.given(a.id)
raise "#{got.inspect}, Rails [0, true, false]" unless got == [0, true, false]
"##,
            )
            .assert_passes();
    }
}

/// So can one that holds the records built on it, loaded or not, and one with a column named `method`. A call that only
/// reads the name, whatever operation the app computes for it, leaves the held records in the count.
#[test]
fn a_reader_given_to_a_record_that_holds_others_is_the_one_counted() {
    for find in ["Shelf.find(id)", "Shelf.includes(:books).find(id)"] {
        probed(&format!("  def self.loading(how)\n    Shelf.public_send(how, :books).to_a.length\n  end\n\n  def self.held(id, op)\n    shelf = {find}\n    shelf.books.build(title: \"draft\")\n    counted = [shelf.books.size, shelf.books.empty?, shelf.books.any?]\n    shelf.public_send(op, :books) {{ [] }}\n    [counted, [shelf.books.size, shelf.books.empty?, shelf.books.any?]]\n  end\n"))
            .edit("db/schema.rb", "create_table \"shelves\", force: :cascade do |t|\n", "create_table \"shelves\", force: :cascade do |t|\n    t.string \"method\"\n")
            .run_ruby(
                r##"s = Shelf.create!(name: "s")
Book.create!(title: "saved", shelf_id: s.id)
raise "not read" unless Probe.loading(:includes) == 1
got = Probe.held(s.id, %w[define singleton method].join("_"))
want = [[2, false, true], [0, true, false]]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
"##,
            )
            .assert_passes();
    }
}

/// The name of the reader a record is given can come from the caller, and the call can be a class's that is no model.
#[test]
fn a_reader_under_a_computed_name_is_the_one_counted() {
    for given in [
        "record.define_singleton_method(name) { [] }",
        "record.define_singleton_method(\"#{name.to_s.chomp('s')}s\") { [] }",
        "record.instance_eval \"def #{name} = []\"",
        "record.singleton_class.send(:define_method, name) { [] }",
        "record.singleton_class.__send__(:define_method, name) { [] }",
        "record.define_singleton_method(:none) { [] }\n    record.singleton_class.send(:alias_method, name, :none)",
        "record.instance_exec { define_singleton_method(name) { [] } }",
        "given = %w[define singleton method].join(\"_\")\n    record.public_send(given, name) { [] }",
        "record.method(:define_singleton_method).call(name) { [] }",
        "Object.instance_method(:define_singleton_method).bind_call(record, name) { [] }",
        "[name].each(&record.singleton_class.method(:attr_accessor))\n    record.posts = []",
    ] {
        probed("  def self.given(id)\n    author = Author.find(id)\n    Giver.give(author, :posts)\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n")
            .write("app/models/giver.rb", &format!("class Giver\n  def self.give(record, name)\n    {given}\n  end\nend\n"))
            .run_ruby(
                r##"a = Author.create!(name: "a")
Post.create!(title: "p", author_id: a.id)
got = Probe.given(a.id)
raise "#{got.inspect}, Rails [0, true, false]" unless got == [0, true, false]
"##,
            )
            .assert_passes();
    }
}

/// A reader the text gives to one record, or to a class a test writes, is kept in the text as well.
#[test]
fn a_reader_spelled_for_one_record_stays_in_the_text() {
    for given in [
        "author.define_singleton_method(:posts) { [] }",
        "name = :posts\n    author.define_singleton_method(name) { [] }",
        "author.singleton_class.send(:define_method, :posts) { [] }",
    ] {
        probed(&format!("{READ_AS_AUTHOR}\n  def self.given\n    author = Author.new\n    {given}\n    author\n  end\n"))
            .run_ruby(KEPT)
            .assert_passes();
    }
    probed(READ_AS_AUTHOR)
        .write("test/models/author_test.rb", "require \"test_helper\"\n\nclass AuthorTest < ActiveSupport::TestCase\n  class Quiet < Author\n    def posts = []\n  end\n\n  test \"quiet\" do\n    assert_equal [], Quiet.new.posts\n  end\nend\n")
        .run_ruby(KEPT)
        .assert_passes();
}

/// An app's own tests replace the reader of a record, and what they run asks the replaced one.
#[test]
fn a_reader_a_test_replaces_is_the_one_asked() {
    for replaced in [
        "author.stubs(:posts).returns([])",
        "author.stubs(posts: [])",
        "name = :posts\n    author.stubs(name => [])",
        "author.expects(:posts).at_least_once.returns([])",
        "return author.stub(:posts, []) { assert_equal [0, true, false], Probe.three(author) }",
        "return assert_equal([0, true, false], author.hushed)",
        "Author.any_instance.stubs(:posts).returns([])",
        "author.define_singleton_method(:posts) { [] }",
        "Author.define_method(:posts) { [] }",
        "give(author, :posts)",
        "author = Quiet.create!(name: \"b\")\n    Post.create!(title: \"p\", author_id: author.id)",
    ] {
        let quiet = if replaced.contains("Quiet") { "def posts = []" } else { "def quiet? = true" };
        let give = if replaced.contains("give(") { "define_singleton_method(name) { [] }" } else { "respond_to?(name)" };
        // `stub` on `self`, as minitest gives it to every object.
        let hushed = if replaced.contains("hushed") { "stub(:posts, []) { [posts.size, posts.empty?, posts.any?] }" } else { "[]" };
        probed("  def self.three(author)\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n")
            .edit("app/models/author.rb", "  has_many :posts\n", &format!("  has_many :posts\n\n  def hushed\n    {hushed}\n  end\n"))
            .write("test/models/author_test.rb", &format!(r##"require "test_helper"
require "minitest/mock"

class AuthorTest < ActiveSupport::TestCase
  class Quiet < Author
    {quiet}
  end

  test "the reader it gives is the one asked" do
    author = Author.create!(name: "a")
    Post.create!(title: "p", author_id: author.id)
    {replaced}
    assert_equal [0, true, false], Probe.three(author)
  end

  private
    def give(record, name)
      record.{give}
    end
end
"##))
            .run_test("test/models/author_test.rb")
            .assert_passes();
    }
}

/// A stub replaces the reader while its test runs: the app's own code still counts.
#[test]
fn a_stub_in_a_test_leaves_the_app_counting() {
    for stubbed in ["author.stubs(:posts).returns([])", "author.stubs(posts: [])", "author.expects(:posts).returns([])", "Author.any_instance.stubs(:posts).returns([])", "author.stub(:posts, []) { author.posts }"] {
        probed(READ_AS_AUTHOR)
            .write("test/models/author_test.rb", &format!("require \"test_helper\"\nrequire \"minitest/mock\"\n\nclass AuthorTest < ActiveSupport::TestCase\n  test \"stubbed\" do\n    author = Author.create!(name: \"a\")\n    {stubbed}\n    assert_equal [], author.posts\n  end\nend\n"))
            .run_ruby(
                r##"asked = File.read("app/models/probe.rb")[/def self\.read_as_author.*?^  end/m]
raise "the reader is not counted:\n#{asked}" unless asked.include?("posts_loaded?")
"##,
            )
            .assert_passes();
    }
}

/// So can the name of the reader a record gives itself, by a method of its class, of one above or below, or of a module.
#[test]
fn a_reader_a_record_gives_itself_is_the_one_counted() {
    const GIVE: &str = "  def give(name)\n    define_singleton_method(name) { [] }\n  end\n";
    for (class, base, body) in [
        ("author", "ApplicationRecord", "  has_many :posts\n\n"),
        ("editor", "Author", ""),
        ("application_record", "ActiveRecord::Base", "  self.abstract_class = true\n\n"),
    ] {
        let name = if class == "application_record" { "ApplicationRecord" } else { &format!("{}{}", class[..1].to_uppercase(), &class[1..]) };
        given_by_itself(with_editor("").write(&format!("app/models/{class}.rb"), &format!("class {name} < {base}\n{body}{GIVE}end\n")));
    }
    given_by_itself(with_editor("  include Gives\n").write("app/models/concerns/gives.rb", &format!("module Gives\n{GIVE}end\n")));
}

fn given_by_itself(app: emit_and_run::Overlay) {
    app.edit("app/models/probe.rb", READ_AS_AUTHOR, "  def self.given(id)\n    author = Editor.find(id)\n    author.give(:posts)\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n")
        .run_ruby(&format!(
            "{}{KEPT}",
            r##"a = Author.create!(name: "a")
Post.create!(title: "p", author_id: a.id)
got = Probe.given(a.id)
raise "#{got.inspect}, Rails [0, true, false]" unless got == [0, true, false]
"##,
        ))
        .assert_passes();
}

/// A computed name that cannot be the association's, one a class that is no model gives itself, a name spelled beside
/// something computed, or a call that only reads the name leaves its reader counted.
#[test]
fn a_computed_name_of_another_shape_leaves_the_reader_counted() {
    for flag in [
        "record.define_singleton_method(\"post#{name}_flag\") { true }",
        "record.define_singleton_method(:posted_flag, ->(*) { name == \"ed\" })",
        "record.define_singleton_method(:posted_flag) { [1].chain([2], [3], [name]).to_a.last == \"ed\" }",
        "read = [record.respond_to?(:posts), Author.includes(:posts).to_a.length, { posts: 1 }.fetch(:posts)]\n    record.define_singleton_method(:posted_flag) { read == [true, 1, 1] }",
        "how = [:includes, :preload][name.length - 2]\n    read = Author.public_send(how, :posts).to_a.length\n    record.define_singleton_method(:posted_flag) { read == 1 }",
        "field = \"name\"\n    record.public_send(\"#{field}=\", name)\n    first = [name, 1].public_send(field.length > 1 ? :first : :last, name.length - 1)\n    record.define_singleton_method(:posted_flag) { record.name == \"ed\" && first == [\"ed\"] }",
    ] {
        probed(&format!("{READ_AS_AUTHOR}\n  def self.flag(record, name)\n    {flag}\n  end\n"))
            .write("app/models/preview.rb", "class Preview\n  ATTRIBUTES = %i[ title url ]\n  attr_accessor *ATTRIBUTES\n\n  def add(names)\n    names.each { |name| define_singleton_method(name) { [] } }\n  end\nend\n")
            .run_ruby(
                r##"a = Author.create!(name: "a")
Post.create!(title: "p", author_id: a.id)
Probe.flag(a, "ed")
raise "not given" unless a.posted_flag
log = Db.capture_sql { Probe.read_as_author(a.id) }
raise "size is not counted: #{log.inspect}" unless log.count { |sql| sql.include?("COUNT(") } == 1
"##,
            )
            .assert_passes();
    }
    with_editor("  include Hooked\n")
        .write("app/models/concerns/hooked.rb", "module Hooked\n  extend ActiveSupport::Concern\n\n  included do\n    delegate :first, to: :shown\n  end\n\n  def shown\n    []\n  end\nend\n")
        .run_ruby(
            r##"asked = File.read("app/models/probe.rb")[/def self\.read_as_author.*?^  end/m]
raise "the reader is not counted:\n#{asked}" unless asked.include?("posts_loaded?")
"##,
        )
        .assert_passes();
}

/// `alias_method :entries, :posts` names the reader and defines another method: the reader is still the only one.
#[test]
fn another_name_for_the_reader_leaves_it_counted() {
    probed(READ_AS_AUTHOR)
        .edit("app/models/author.rb", "  has_many :posts\n", "  has_many :posts\n  alias_method :entries, :posts\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
got = nil
log = Db.capture_sql { got = Probe.read_as_author(a.id) }
raise "#{got.inspect}, Rails #{([[3, false, true]] * 2).inspect}" unless got == [[3, false, true]] * 2
raise "size is not counted: #{log.inspect}" unless log.count { |sql| sql.include?("COUNT(") } == 1
"##,
        )
        .assert_passes();
}

/// A concern's `included do` that defines the reader keeps it, whatever the emit makes of the block.
#[test]
fn a_reader_a_concern_s_hook_defines_is_the_one_asked() {
    for statement in [
        "define_method(:posts) { shown }",
        "alias_method :posts, :shown",
        "attr :posts",
        "attr_reader :posts",
        "attr_accessor :posts",
        "class_eval { attr_reader :posts }",
        "class_eval { attr_accessor :posts }",
        "delegate :posts, to: :shown",
    ] {
        with_editor("  include Hooked\n")
            .write("app/models/concerns/hooked.rb", &format!("module Hooked\n  extend ActiveSupport::Concern\n\n  included do\n    {statement}\n  end\n\n  def shown\n    []\n  end\nend\n"))
            .run_ruby(
                r##"asked = File.read("app/models/probe.rb")[/def self\.read_as_author.*?^  end/m]
raise "the reader is passed over:\n#{asked}" unless asked.include?("author.posts.size") && !asked.include?("posts_loaded?")
"##,
            )
            .assert_passes();
    }
}

const WRITER: &str = "class Writer < ApplicationRecord\n  self.abstract_class = true\n  has_many :drafts, class_name: \"Post\", foreign_key: :author_id\n\n  def three\n    [drafts.size, drafts.empty?, drafts.any?]\n  end\nend\n";

/// A method of an abstract model runs on records of the models under it, one of which has a reader of its own or declares
/// the association again.
#[test]
fn a_reader_below_an_abstract_model_is_the_one_counted() {
    for body in [
        "  has_many :drafts, -> { where(title: \"draft\") }, class_name: \"Post\", foreign_key: :author_id\n",
        "  def drafts\n    super.select { |post| post.title == \"draft\" }\n  end\n",
        "  def shown\n    Post.where(author_id: id, title: \"draft\").to_a\n  end\n  alias drafts shown\n",
    ] {
        app()
            .write("app/models/writer.rb", WRITER)
            .write("app/models/novelist.rb", &format!("class Novelist < Writer\n  self.table_name = \"authors\"\n{body}end\n"))
            .run_ruby(
                r##"novelist = Novelist.create!(name: "n")
Post.create!(title: "out", author_id: novelist.id)
got = [Novelist.find(novelist.id).three]
Post.create!(title: "draft", author_id: novelist.id)
got << Novelist.find(novelist.id).three
raise "#{got.inspect}, Rails [[0, true, false], [1, false, true]]" unless got == [[0, true, false], [1, false, true]]
asked = File.read("app/models/writer.rb")[/def three.*?^  end/m]
raise "the reader is passed over:\n#{asked}" if asked.include?("drafts_loaded?")
"##,
            )
            .assert_passes();
    }
}

/// A macro of the model below gives it a reader too: the abstract model's method asks that one.
#[test]
fn a_reader_a_macro_gives_below_an_abstract_model_is_the_one_asked() {
    for call in ["has_many_attached", "has_one_attached", "has_rich_text"] {
        app()
            .write("app/models/writer.rb", WRITER)
            .write("app/models/novelist.rb", &format!("class Novelist < Writer\n  self.table_name = \"authors\"\n  {call} :drafts\nend\n"))
            .edit("db/schema.rb", "ActiveRecord::Schema.define do\n", STORAGE)
            .run_ruby(
                r##"asked = File.read("app/models/writer.rb")[/def three.*?^  end/m]
raise "the reader is passed over:\n#{asked}" unless asked.include?("drafts.size") && !asked.include?("drafts_loaded?")
"##,
            )
            .assert_passes();
    }
}

const STORAGE: &str = r##"ActiveRecord::Schema.define do
  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key"
    t.string "filename"
    t.string "content_type"
    t.text "metadata"
    t.string "service_name"
    t.integer "byte_size"
    t.string "checksum"
    t.datetime "created_at"
  end
  create_table "active_storage_attachments", force: :cascade do |t|
    t.string "name"
    t.string "record_type"
    t.integer "record_id"
    t.integer "blob_id"
    t.datetime "created_at"
  end
  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name"
    t.text "body"
    t.string "record_type"
    t.integer "record_id"
    t.datetime "created_at"
    t.datetime "updated_at"
  end
"##;

/// The module that defines the reader can be mixed in from outside the class.
#[test]
fn a_reader_an_initializer_prepends_is_the_one_counted() {
    own_reader_in(
        with_editor("")
            .write("app/models/concerns/curated.rb", CURATED)
            .write("config/initializers/curated.rb", "Rails.application.config.to_prepare do\n  Author.prepend(Curated)\nend\n"),
    );
}

/// A local named after the model may hold an object that is none, or a record of a model with a `posts` of its own that
/// is no association: each answers from its own reader.
#[test]
fn an_owner_that_may_be_another_class_keeps_its_own_reader() {
    probed(
        r##"  def self.author_or_basket(model)
    author = model ? Author.first : Basket.new
    [author.posts.size, author.posts.empty?, author.posts.any?]
  end

  def self.author_or_shelf(model)
    author = model ? Author.first : Shelf.first
    [author.posts.size, author.posts.empty?, author.posts.any?]
  end

  def self.basket_size
    basket = Basket.new
    basket.posts.size
  end
"##,
    )
    .write("app/models/basket.rb", "class Basket\n  def posts\n    [1, 2]\n  end\nend\n")
    .edit("app/models/shelf.rb", "  has_many :books\n", "  has_many :books\n\n  def posts\n    []\n  end\n")
    .run_ruby(
        r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
Shelf.create!(name: "s")
got = [true, false].flat_map { |model| [Probe.author_or_basket(model), Probe.author_or_shelf(model)] } + [Probe.basket_size]
want = [[3, false, true], [3, false, true], [2, false, true], [0, true, false], 2]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
"##,
    )
    .assert_passes();
}

/// A union's arm that has no `posts` at all is not passed over for the arm its name picks: the call Rails refuses is
/// `posts`, and it is `posts` that is refused.
#[test]
fn an_arm_without_the_association_keeps_the_reader() {
    probed("  def self.either(model)\n    author = model ? Author.first : Shelf.first\n    author.posts.size\n  end\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
Shelf.create!(name: "s")
raise "an Author's" unless Probe.either(true) == 3
refused = begin
  Probe.either(false)
rescue NoMethodError => e
  e.name
end
raise "#{refused.inspect}, Rails :posts" unless refused == :posts
"##,
        )
        .assert_passes();
}

/// A parameter no type says is a model may hold a record of another one, whose key would count another author's posts,
/// or an object that is none: it is asked its class, once, and each of those answers from its own reader.
#[test]
fn an_owner_known_by_its_name_alone_is_asked_its_class() {
    probed("  # No call in the app says what `author` is.\n  def self.named(author)\n    [author.posts.size, author.posts.empty?, author.posts.any?]\n  end\n\n  def self.named_by_a_call(page)\n    page.author.posts.size\n  end\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
board = Board.create!(name: "b")
Post.create!(title: "pinned", board_id: board.id)
raise "the two keys must be the same" unless a.id == board.id
owners = [Author.find(a.id), Board.find(board.id), Struct.new(:posts).new([1, 2])]
got = nil
log = Db.capture_sql { got = owners.map { |owner| Probe.named(owner) } }
want = [[3, false, true], [1, false, true], [2, false, true]]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
raise "the author's posts are read: #{log.inspect}" if log.any? { |sql| sql.include?("title") && sql.include?("author_id = ") }
Page = Struct.new(:owner, :reads) do
  def author
    self.reads += 1
    owner
  end
end
got = owners.map { |owner| page = Page.new(owner, 0); [Probe.named_by_a_call(page), page.reads] }
raise "#{got.inspect}, Rails [[3, 1], [1, 1], [2, 1]]" unless got == [[3, 1], [1, 1], [2, 1]]
"##,
        )
        .assert_passes();
}

/// An author with three posts and a board with none, under one id: a count by the wrong key answers three.
const AUTHOR_AND_BOARD: &str = r##"author = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: author.id) }
board = Board.create!(name: "b")
raise "the two keys must be the same" unless author.id == board.id
OF_AUTHOR = [3, false, true]
OF_BOARD = [0, true, false]
def expect(label, got, want)
  raise "#{label}: #{got.inspect}, Rails #{want.inspect}" unless got == want
end
"##;

/// A type says which model an owner should be, not which it is: a local is assigned again in a block, an ivar in a method
/// called in between, a reader is another one below, a method is called by reference. The record's own reader answers.
#[test]
fn an_owner_that_is_not_what_its_type_says_keeps_its_own_reader() {
    probed(
        r##"  def self.three(owner)
    [owner.posts.size, owner.posts.empty?, owner.posts.any?]
  end

  def self.three_by_reference
    [three(Author.first), Board.all.to_a.map(&method(:three))]
  end

  def self.assigned_in_a_block
    owner = Author.first
    [1].each { |_| owner = Board.first }
    [owner.posts.size, owner.posts.empty?, owner.posts.any?]
  end

  def self.assigned_in_a_loop
    owner = Author.first
    2.times.map do
      answer = [owner.posts.size, owner.posts.empty?, owner.posts.any?]
      owner = Board.first
      answer
    end
  end

  # A shelf holds the books built on it, so its count asks the held ones too.
  def self.assigned_past_a_shelf
    owner = Shelf.first
    [1].each { |_| owner = Struct.new(:books).new([1, 2]) }
    [owner.books.size, owner.books.empty?, owner.books.any?]
  end
"##,
    )
    .write("app/models/report.rb", "class Report
  def owner
    Author.first
  end

  def three
    [owner.posts.size, owner.posts.empty?, owner.posts.any?]
  end

  def three_after_a_turn
    @owner = Author.first
    turn
    [@owner.posts.size, @owner.posts.empty?, @owner.posts.any?]
  end

  def turn
    @owner = Board.first
  end
end
")
    .write("app/models/board_report.rb", "class BoardReport < Report
  def owner
    Board.first
  end
end
")
    .run_ruby(&format!(
        "{AUTHOR_AND_BOARD}{}",
        r##"Shelf.create!(name: "s")
expect("by reference", Probe.three_by_reference, [OF_AUTHOR, [OF_BOARD]])
expect("in a block", Probe.assigned_in_a_block, OF_BOARD)
expect("in a loop", Probe.assigned_in_a_loop, [OF_AUTHOR, OF_BOARD])
expect("past a shelf", Probe.assigned_past_a_shelf, [2, false, true])
expect("overridden below", [Report.new.three, BoardReport.new.three], [OF_AUTHOR, OF_BOARD])
expect("an ivar", Report.new.three_after_a_turn, OF_BOARD)
"##
    ))
    .assert_passes();
}

/// `self` may be another model's record too: in a block it runs, in a concern under a model's name that another model
/// includes, in a concern an initializer gives to another model.
#[test]
fn a_self_of_another_model_keeps_its_own_reader() {
    app()
        .edit("app/models/author.rb", "  has_many :posts
", "  include Countable
  has_many :posts

  def three_of(board)
    board.instance_eval { [posts.size, posts.empty?, posts.any?] }
  end
")
        .edit("app/models/board.rb", "  has_many :posts
", "  include Author::Tallied
  has_many :posts
")
        .write("app/models/concerns/countable.rb", "module Countable
  def three
    [posts.size, posts.empty?, posts.any?]
  end
end
")
        .write("app/models/author/tallied.rb", "module Author::Tallied
  def tally
    [posts.size, posts.empty?, posts.any?]
  end
end
")
        .write("config/initializers/countable.rb", "Rails.application.config.to_prepare do
  Board.include(Countable)
end
")
        .run_ruby(&format!(
            "{AUTHOR_AND_BOARD}{}",
            r##"expect("in a block", author.three_of(board), OF_BOARD)
expect("in a model's concern", board.tally, OF_BOARD)
expect("in a concern", [author.three, board.three], [OF_AUTHOR, OF_BOARD])
"##
        ))
        .assert_passes();
}

/// In an app with no scope and no association chain, only the three calls bring the relation pass in, and they are all it
/// rewrites: not an ivar another method bound to the collection, not a concern several models share.
#[test]
fn an_app_that_only_counts_gets_the_count_alone() {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/concerns/countable.rb", "module Countable\n  extend ActiveSupport::Concern\n\n  def beside\n    [self.posts.size, self.posts.first(2).length]\n  end\nend\n")
        .write("app/models/author.rb", "class Author < ApplicationRecord\n  include Countable\n  has_many :posts\n\n  def post_count\n    self.posts.size\n  end\nend\n")
        .write("app/models/board.rb", "class Board < ApplicationRecord\n  include Countable\n  has_many :posts\nend\n")
        .write("app/models/post.rb", "class Post < ApplicationRecord\n  belongs_to :author, optional: true\n  belongs_to :board, optional: true\nend\n")
        .write("app/models/page.rb", "class Page\n  def initialize(author)\n    @posts = author.posts\n  end\n\n  def two\n    @posts.first(2).length\n  end\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"authors\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"boards\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"title\"\n    t.integer \"author_id\"\n    t.integer \"board_id\"\n  end\nend\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
5.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
a = Author.find(a.id)
size = nil
log = Db.capture_sql { size = a.post_count }
raise "the count reads the rows: #{log.inspect}" unless log.length == 1 && log[0].include?("COUNT(")
got = [size, a.beside, Page.new(a).two]
raise "#{got.inspect}, Rails [5, [5, 2], 2]" unless got == [5, [5, 2], 2]
copied = %w[author board].select { |model| File.read("app/models/#{model}.rb").include?("def beside") }
raise "the concern's method is copied, whole, into #{copied.inspect}" unless copied.empty?
"##,
        )
        .assert_passes();
}

const LATE: &str = r##"  has_many :posts
  has_many :late_posts, -> { author = Author.first
    where("posts.id > ?", author.posts.size) }, class_name: "Post"
  has_many :late_authors, through: :late_posts, source: :author
"##;

/// A scope's own body counts too, and asks its owner once: the scope of a model, and the one of the association another
/// goes through.
#[test]
fn a_count_inside_a_scope_asks_its_owner_once() {
    app()
        .edit("app/models/board.rb", "  has_many :posts\n", LATE)
        .edit("app/models/post.rb", "class Post < ApplicationRecord\n", "class Post < ApplicationRecord\n  scope :past, ->(author) { where(\"posts.id > ?\", author.posts.size) }\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
b = Author.create!(name: "b")
board = Board.create!(name: "b")
Post.create!(title: "early", board_id: board.id, author_id: b.id)
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
Post.create!(title: "late", board_id: board.id, author_id: b.id)
got = []
log = Db.capture_sql { got = [Post.past(a).map(&:title), board.late_authors.map(&:name)] }
want = [["p2", "late"], ["b"]]
raise "#{got.inspect}, Rails #{want.inspect}" unless got == want
raise "a scope reads the rows it counts: #{log.inspect}" unless log.count { |sql| sql.include?("COUNT(") } == 2 && log.length == 5
{ "post" => /def self\.past.*?^  end/m, "board" => /def late_authors$.*?^  end/m }.each do |model, method|
  asked = File.read("app/models/#{model}.rb")[method].scan("author.is_a?(Author)").length
  raise "#{model}'s owner is asked #{asked} times" unless asked == 1
end
"##,
        )
        .assert_passes();
    with_editor("  def posts\n    super.reject { |post| post.title == \"draft\" }\n  end\n")
        .edit("app/models/board.rb", "  has_many :posts\n", LATE)
        .run_ruby(
            r##"asked = File.read("app/models/board.rb")[/def late_authors$.*?^  end/m]
raise "the reader is passed over:\n#{asked}" unless asked.include?("author.posts.size") && !asked.include?("posts_loaded?")
"##,
        )
        .assert_passes();
}

/// The local that holds an owner read once is the call's own: neither the method's local nor another call's.
#[test]
fn the_owner_s_local_is_the_call_s_own() {
    let run = probed("  def self.beside_a_local\n    __rh_posts_owner = :kept\n    [Author.first.posts.size, Author.last.posts.size, __rh_posts_owner]\n  end\n")
        .run_ruby(
            r##"a = Author.create!(name: "a")
3.times { |i| Post.create!(title: "p#{i}", author_id: a.id) }
Author.create!(name: "b")
got = Probe.beside_a_local
raise "#{got.inspect}, Rails [3, 0, :kept]" unless got == [3, 0, :kept]
source = File.read("app/models/probe.rb")[/def self\.beside_a_local.*?^  end/m]
owners = source.scan(/\((__rh_\w+) = Author/).flatten
raise "one local for two calls: #{owners.inspect}" unless owners.length == 2 && owners.uniq == owners
"##,
        );
    run.assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn has_many_size_empty_and_any_answer_as_rails_does_on_spinel() {
    let run = app().run_spinel_with_db("Probe.spinel_run\nputs \"has_many cardinality passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("has_many cardinality passed"), "{}", run.stdout);
}
