//! What a has_many's owner gives to a record made on the list, and when: a list with a condition, one that says `inverse_of: false`, one
//! that the class below reads its own way, and what waits on a list as it is emptied, or as a create raises. The values are
//! ActiveRecord 8.1.4's, for the same models.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/shelf.rb", r##"class Shelf < ApplicationRecord
  has_many :books
  has_many :red_books, -> { where(color: "red") }, class_name: "Book"
  has_many :plum_books, -> { where(color: "plum") }, class_name: "Book"
  has_many :no_books, -> { none }, class_name: "Book"
  has_many :notices, as: :about
  has_many :loose_notices, as: :about, class_name: "Notice", inverse_of: false
  has_many :red_notices, -> { where(color: "red") }, as: :about, class_name: "Notice"
  has_many :links
  has_many :tags, through: :links
  has_many :no_tags, -> { none }, through: :links, source: :tag

  def self.dropping(shelf, tag)
    @dropping = shelf
    @dropped = tag
  end

  # What the `after_initialize` of a join's row does: one record is taken off the list while another is put on it.
  def self.drop_first
    shelf = @dropping
    return if shelf.nil?
    @dropping = nil
    shelf.drop(@dropped)
  end

  def drop(tag)
    tags.delete(tag)
  end

  def links_written
    Link.where(shelf_id: id).map { |row| row.tag.name.to_s }.sort
  end

  def self.none_cleared_new
    shelf = Shelf.new(name: "mine")
    shelf.no_tags.build(name: "a")
    shelf.no_tags.clear
    shelf.save!
    [Tag.count, Link.count]
  end

  def self.none_deleted_saved
    shelf = Shelf.create!(name: "mine")
    shelf.no_tags.build(name: "a")
    shelf.no_tags.delete_all
    shelf.save!
    [Tag.count, Link.count]
  end

  def self.none_cleared_kept
    shelf = Shelf.create!(name: "mine")
    list = shelf.no_tags
    list.build(name: "a")
    list.clear
    shelf.save!
    [Tag.count, Link.count]
  end

  def self.refused_direct
    shelf = Shelf.create!(name: "mine")
    Book.create!(title: "first", isbn: "1")
    raised = false
    begin
      shelf.red_books.create(title: "a", isbn: "1")
    rescue ActiveRecord::RecordNotUnique
      raised = true
    end
    waiting = shelf.red_books.to_a.size
    Book.delete_all
    shelf.save!
    [raised, waiting, Book.count]
  end

  def self.refused_loaded
    shelf = Shelf.create!(name: "mine")
    Book.create!(title: "first", isbn: "1")
    list = shelf.red_books
    list.to_a
    raised = false
    begin
      list.create!(title: "a", isbn: "1")
    rescue ActiveRecord::RecordNotUnique
      raised = true
    end
    waiting = list.to_a.size
    Book.delete_all
    shelf.save!
    [raised, waiting, Book.count]
  end

  def self.block_refused
    shelf = Shelf.create!(name: "mine")
    raised = false
    begin
      shelf.books.create! { |book| book.title = "bad" }
    rescue ActiveRecord::RecordInvalid
      raised = true
    end
    [raised, shelf.books.size, shelf.save, Book.count]
  end

  def self.block_refused_kept
    shelf = Shelf.create!(name: "mine")
    list = shelf.tags
    raised = false
    begin
      list.create! { |tag| tag.name = "bad" }
    rescue ActiveRecord::RecordInvalid
      raised = true
    end
    [raised, shelf.tags.size, shelf.save, Tag.count]
  end

  def self.block_kept_waits
    shelf = Shelf.create!(name: "mine")
    list = shelf.tags
    tag = list.create { |one| one.name = "bad" }
    size = shelf.tags.size
    tag.name = "good"
    [size, shelf.save, shelf.links_written]
  end

  def self.block_created_kept
    shelf = Shelf.create!(name: "mine")
    list = shelf.tags
    list.create! { |tag| tag.name = "a" }
    [shelf.links_written, shelf.tags.size]
  end

  def self.block_created
    shelf = Shelf.create!(name: "mine")
    book = shelf.red_books.create! { |one| one.title = "a" }
    [book.color, book.shelf_id == shelf.id, shelf.red_books.size, shelf.save, Book.count]
  end

  def self.block_in_part
    shelf = Shelf.create!(name: "mine")
    part = shelf.red_books.where(title: "zz")
    part.to_a
    book = part.create! { |one| one.title = "a" }
    [part.to_a.size, book.color, book.shelf_id == shelf.id, shelf.red_books.to_a.size]
  end

  def self.row_left_to_write
    shelf = Shelf.create!(name: "mine")
    first = Tag.create!(name: "a")
    second = Tag.create!(name: "b")
    Shelf.transaction do
      shelf.tags << first
      raise ActiveRecord::Rollback
    end
    Shelf.dropping(shelf, first)
    shelf.tags << second
    shelf.save!
    shelf.links_written
  end

  def self.row_left_to_create
    shelf = Shelf.create!(name: "mine")
    first = Tag.create!(name: "a")
    Shelf.transaction do
      shelf.tags << first
      raise ActiveRecord::Rollback
    end
    Shelf.dropping(shelf, first)
    shelf.tags.create!(name: "b")
    shelf.save!
    shelf.links_written
  end

  def self.apart_built
    shelf = Shelf.new(name: "mine")
    notice = shelf.loose_notices.build(text: "a")
    alone = [notice.about.nil?, notice.about_type, notice.valid?, notice.errors.to_a]
    [alone, shelf.save, shelf.errors.to_a, Notice.count]
  end

  def self.apart_saved
    shelf = Shelf.create!(name: "mine")
    notice = shelf.loose_notices.build(text: "a")
    [notice.valid?, shelf.save, Notice.where(about_id: shelf.id, about_type: "Shelf").count]
  end

  def self.together_built
    shelf = Shelf.new(name: "mine")
    notice = shelf.red_notices.build(text: "a")
    same = notice.about.equal?(shelf)
    [same, notice.valid?, shelf.save, Notice.where(about_id: shelf.id, color: "red").count]
  end

  def self.seen_saved
    shelf = Shelf.create!(name: "mine")
    book = shelf.red_books.build(title: "a")
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.seen_saved_key
    shelf = Shelf.create!(name: "mine")
    other = Shelf.create!(name: "other")
    book = shelf.red_books.build(title: "a", shelf_id: other.id)
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.seen_saved_owner
    shelf = Shelf.create!(name: "mine")
    other = Shelf.create!(name: "other")
    book = shelf.red_books.new(title: "a", shelf: other)
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.seen_saved_hash
    shelf = Shelf.create!(name: "mine")
    other = Shelf.create!(name: "other")
    given = { title: "a", shelf_id: other.id }
    book = shelf.red_books.build(given)
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.seen_new
    shelf = Shelf.new(name: "mine")
    book = shelf.red_books.build(title: "a")
    [book.seen, book.color]
  end

  def self.seen_color
    shelf = Shelf.new(name: "mine")
    book = shelf.red_books.build(color: "blue")
    bare = shelf.red_books.build
    [book.seen, bare.seen]
  end

  def self.replaced_built
    BlueShelf.create!(name: "mine")
    shelf = Shelf.find_by!(name: "mine")
    book = shelf.plum_books.build(title: "a")
    shelf.save!
    [book.color, book.shelf_id.nil?, book.new_record?, Book.count]
  end

  def self.replaced_new
    BlueShelf.create!(name: "mine")
    shelf = Shelf.find_by!(name: "mine")
    book = shelf.plum_books.new(title: "a")
    [book.color, book.shelf_id.nil?]
  end

  def self.scoped_cleared_kept
    shelf = Shelf.create!(name: "mine")
    shelf.red_books.create!(title: "a")
    shelf.books.create!(title: "b")
    list = shelf.red_books
    list.build(title: "c")
    list.clear
    shelf.save!
    [Book.count, Book.where(shelf_id: nil).count, Shelf.find(shelf.id).books.size]
  end

  def self.scoped_cleared
    shelf = Shelf.create!(name: "mine")
    shelf.red_books.create!(title: "a")
    shelf.red_books.clear
    [Book.count, Book.where(shelf_id: nil).count]
  end

  def self.invalid_waits
    shelf = Shelf.create!(name: "mine")
    book = shelf.red_books.create(title: "bad")
    waiting = shelf.red_books.to_a.size
    book.title = "good"
    shelf.save!
    [waiting, Book.count, book.color, book.shelf_id == shelf.id]
  end

  def self.seen_kept
    shelf = Shelf.create!(name: "mine")
    other = Shelf.create!(name: "other")
    list = shelf.red_books
    book = list.build(title: "a", shelf_id: other.id)
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.seen_created
    shelf = Shelf.create!(name: "mine")
    other = Shelf.create!(name: "other")
    book = shelf.red_books.create_or_find_by!(title: "a", shelf_id: other.id)
    [book.seen == "#{shelf.id} red mine", book.shelf_id == shelf.id]
  end

  def self.replaced_above
    shelf = Shelf.create!(name: "mine")
    book = shelf.plum_books.build(title: "a")
    shelf.save!
    [book.color, book.shelf_id == shelf.id, Book.count]
  end

  def self.block_on_list_read
    shelf = Shelf.create!(name: "mine")
    shelf.red_books.create!(title: "old")
    shelf = Shelf.find(shelf.id)
    first = shelf.red_books.to_a.first
    first.title = "changed"
    shelf.red_books.create! { |one| one.title = "a" }
    shelf.red_books.map { |one| one.title }
  end
end
"##)
        .write("app/models/blue_shelf.rb", r##"class BlueShelf < Shelf
  def plum_books
    Book.where(color: "blue")
  end
end
"##)
        .write("app/models/book.rb", r##"class Book < ApplicationRecord
  belongs_to :shelf, optional: true
  validates :title, exclusion: { in: ["bad"] }
  after_initialize :note_owner, if: :new_record?

  def note_owner
    self.seen = "#{shelf_id} #{color} #{shelf.nil? ? "none" : shelf.name}"
  end
end
"##)
        .write("app/models/notice.rb", r##"class Notice < ApplicationRecord
  belongs_to :about, polymorphic: true
end
"##)
        .write("app/models/tag.rb", r##"class Tag < ApplicationRecord
  has_many :links
  validates :name, exclusion: { in: ["bad"] }
end
"##)
        .write("app/models/link.rb", r##"class Link < ApplicationRecord
  belongs_to :shelf
  belongs_to :tag
  after_initialize :drop_one, if: :new_record?

  def drop_one
    Shelf.drop_first
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.clean
    [Link, Tag, Notice, Book, Shelf].each(&:delete_all)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "shelves", force: :cascade do |t|
    t.string "name"
    t.string "type"
  end
  create_table "books", force: :cascade do |t|
    t.integer "shelf_id"
    t.string "title"
    t.string "color"
    t.string "seen"
    t.string "isbn"
    t.index ["isbn"], unique: true
  end
  create_table "notices", force: :cascade do |t|
    t.integer "about_id"
    t.string "about_type"
    t.string "text"
    t.string "color"
  end
  create_table "tags", force: :cascade do |t|
    t.string "name"
  end
  create_table "links", force: :cascade do |t|
    t.integer "shelf_id"
    t.integer "tag_id"
  end
end
"##)
}

pub fn passes(run: emit_and_run::Run) {
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

pub const EMPTIED: &str = r##"Probe.clean
got = Shelf.none_cleared_new
raise "a new owner's joined list with no rows, cleared: #{got.inspect}" unless got == [0, 0]
Probe.clean
got = Shelf.none_deleted_saved
raise "a saved owner's joined list with no rows, delete_all: #{got.inspect}" unless got == [0, 0]
Probe.clean
got = Shelf.none_cleared_kept
raise "that list kept in a name: #{got.inspect}" unless got == [0, 0]
puts "probe passed"
"##;

pub const REFUSED: &str = r##"Probe.clean
got = Shelf.refused_direct
raise "a create whose save raised: #{got.inspect}" unless got == [true, 0, 0]
Probe.clean
got = Shelf.refused_loaded
raise "one on a list kept in a name and read: #{got.inspect}" unless got == [true, 0, 0]
puts "probe passed"
"##;

pub const BLOCKS: &str = r##"Probe.clean
got = Shelf.block_refused
raise "a create! with a block, not valid: #{got.inspect}" unless got == [true, 0, true, 0]
Probe.clean
got = Shelf.block_refused_kept
raise "that on a joined list kept in a name: #{got.inspect}" unless got == [true, 0, true, 0]
Probe.clean
got = Shelf.block_kept_waits
raise "a create with a block, not valid, on a joined list kept in a name: #{got.inspect}" unless got == [1, true, ["good"]]
Probe.clean
got = Shelf.block_created_kept
raise "a create! with a block on a joined list kept in a name: #{got.inspect}" unless got == [["a"], 1]
Probe.clean
got = Shelf.block_created
raise "a create! with a block: #{got.inspect}" unless got == ["red", true, 1, true, 1]
Probe.clean
got = Shelf.block_in_part
raise "a create! with a block on a part of a list already read, which does not show it: #{got.inspect}" unless got == [0, "red", true, 1]
puts "probe passed"
"##;

pub const ROWS: &str = r##"Probe.clean
got = Shelf.row_left_to_write
raise "<<, with a row still to write: #{got.inspect}" unless got == ["b"]
Probe.clean
got = Shelf.row_left_to_create
raise "create!, with a row still to write: #{got.inspect}" unless got == ["b"]
puts "probe passed"
"##;

pub const APART: &str = r##"Probe.clean
got = Shelf.apart_built
raise "a polymorphic list with inverse_of: false: #{got.inspect}" unless got == [[true, "Shelf", false, ["About must exist"]], false, ["Loose notices is invalid"], 0]
Probe.clean
got = Shelf.apart_saved
raise "its saved owner's: #{got.inspect}" unless got == [true, true, 1]
Probe.clean
got = Shelf.together_built
raise "one that says nothing of its inverse: #{got.inspect}" unless got == [true, true, true, 1]
puts "probe passed"
"##;

pub const SEEN: &str = r##"Probe.clean
got = Shelf.seen_saved
raise "after_initialize, a saved owner: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.seen_saved_key
raise "another's key given: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.seen_saved_owner
raise "another owner given: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.seen_saved_hash
raise "attributes in a variable: #{got.inspect}" unless got == [true, true]
Probe.clean
got = Shelf.seen_new
raise "a new owner: #{got.inspect}" unless got == [" red mine", "red"]
Probe.clean
got = Shelf.seen_color
raise "a color of the caller's: #{got.inspect}" unless got == [" blue mine", " red mine"]
puts "probe passed"
"##;

pub const REPLACED: &str = r##"Probe.clean
got = Shelf.replaced_built
raise "a list that the class below reads its own way: #{got.inspect}" unless got == ["blue", true, true, 0]
Probe.clean
got = Shelf.replaced_new
raise "new: #{got.inspect}" unless got == ["blue", true]
puts "probe passed"
"##;
