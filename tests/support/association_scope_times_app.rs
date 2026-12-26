//! `Time.zone.now`, `Time.zone.today`, `Time.current` and `1.day.ago` in an association's scope (#1744), read and
//! preloaded. Shared by `emit_and_run::association_scope_times` (ruby) and `spinel_toolchain::association_scope_times`.
//! The expected values are ActiveRecord 8.1.4's, at 2026-03-10 18:00 UTC, which is the 11th in the app's zone.

use super::emit_and_run;

pub const TEST: &str = "test/models/shelf_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/application.rb",
            "    # config.time_zone = \"Central Time (US & Canada)\"\n",
            "    config.time_zone = \"Tokyo\"\n",
        )
        .edit(
            "db/schema.rb",
            "  add_foreign_key ",
            r#"  create_table "shelves", force: :cascade do |t|
    t.string "name"
  end

  create_table "books", force: :cascade do |t|
    t.integer "shelf_id"
    t.string "title"
    t.datetime "due_at"
    t.date "due_on"
  end

  add_foreign_key "#,
        )
        .write(
            "app/models/shelf.rb",
            r#"class Shelf < ApplicationRecord
  GRACE = 2.days
  has_many :books
  has_many :overdue, -> { where("due_at < ?", Time.zone.now).order(:id) }, class_name: "Book"
  has_many :due_today, -> { where(due_on: Time.zone.today) }, class_name: "Book"
  has_many :due_soon, -> { where(due_on: Time.zone.yesterday..Time.zone.tomorrow).order(:id) }, class_name: "Book"
  has_many :recent, -> { where("due_at > ?", 1.day.ago).order(:id) }, class_name: "Book"
  has_many :graced, -> { where(due_at: GRACE.ago..Time.current).order(:id) }, class_name: "Book"
  has_many :stamped, -> { where(title: [Stamp.new.httpdate, Stamp.new.to_fs(:db)]).order(:id) }, class_name: "Book"
  has_one :latest, -> { where("due_at <= ?", Time.zone.now).order(due_at: :desc) }, class_name: "Book"
end
"#,
        )
        .write("app/models/stamp.rb", "class Stamp\n  def httpdate\n    \"old\"\n  end\n\n  def to_fs(format)\n    format == :db ? \"now\" : \"\"\n  end\nend\n")
        .write(
            "app/models/book.rb",
            r#"class Book < ApplicationRecord
  belongs_to :shelf
  belongs_to :open_shelf, -> { where("? > '2020-01-01'", Time.zone.now) }, class_name: "Shelf", foreign_key: :shelf_id, optional: true
  belongs_to :closed_shelf, -> { where("? < '2020-01-01'", Time.zone.now) }, class_name: "Shelf", foreign_key: :shelf_id, optional: true
end
"#,
        )
        .write(
            TEST,
            r#"require "test_helper"

class ShelfTest < ActiveSupport::TestCase
  test "an association's scope reads the clock and the app's zone" do
    travel_to Time.utc(2026, 3, 10, 18, 0, 0) do
      shelf = Shelf.create!(name: "a")
      Book.create!(shelf_id: shelf.id, title: "old", due_at: Time.utc(2026, 3, 1), due_on: Date.new(2026, 3, 1))
      Book.create!(shelf_id: shelf.id, title: "yesterday", due_at: Time.utc(2026, 3, 9, 20), due_on: Date.new(2026, 3, 10))
      Book.create!(shelf_id: shelf.id, title: "now", due_at: Time.utc(2026, 3, 10, 17), due_on: Date.new(2026, 3, 11))
      Book.create!(shelf_id: shelf.id, title: "later", due_at: Time.utc(2026, 3, 12), due_on: Date.new(2026, 3, 12))

      assert_equal ["old", "yesterday", "now"], shelf.overdue.map(&:title)
      assert_equal ["now"], shelf.due_today.map(&:title)
      assert_equal ["yesterday", "now", "later"], shelf.due_soon.map(&:title)
      assert_equal ["yesterday", "now", "later"], shelf.recent.map(&:title)
      assert_equal ["yesterday", "now"], shelf.graced.map(&:title)
      assert_equal "now", shelf.latest.title
      assert_equal ["old", "now"], shelf.stamped.map(&:title)

      loaded = Shelf.includes(:overdue, :due_today, :recent).find(shelf.id)
      assert_equal ["old", "yesterday", "now"], loaded.overdue.map(&:title)
      assert_equal ["now"], loaded.due_today.map(&:title)
      assert_equal ["yesterday", "now", "later"], loaded.recent.map(&:title)

      book = Book.find_by!(title: "old")
      assert_equal "a", book.open_shelf.name
      assert_nil book.closed_shelf
    end
  end
end
"#,
        )
}
