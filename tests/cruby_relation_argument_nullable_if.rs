//! Tests that passing a nullable conditional (`cond ? rel : nil`, `cond ? nil : rel`,
//! or `cond ? owner.items : nil`) to a method that queries the parameter when present
//! is accepted, while mixing a loaded array (`to_a`) with a relation stays reported.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :shelves do |t|
    t.string :name, null: false
  end
  create_table :books do |t|
    t.integer :shelf_id, null: false
    t.string :title, null: false
  end
end
"#;

const APP_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const SHELF_MODEL: &str = r#"class Shelf < ApplicationRecord
  has_many :books
end
"#;

const BOOK_MODEL: &str = r#"class Book < ApplicationRecord
  belongs_to :shelf

  def self.filter_ids(scope)
    return [] unless scope
    scope.select(:id).map(&:id)
  end

  def self.run_cases(shelf, flag)
    rel = where(shelf_id: shelf.id)
    a = filter_ids(flag ? rel : nil)
    b = filter_ids(flag ? nil : rel)
    c = filter_ids(flag ? shelf.books : nil)
    [a.size, b.size, c.size]
  end
end
"#;

#[test]
fn nullable_if_relation_argument_is_accepted_and_runs() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APP_RECORD)
        .write("app/models/shelf.rb", SHELF_MODEL)
        .write("app/models/book.rb", BOOK_MODEL)
        .write(
            "test/models/book_test.rb",
            r##"require "test_helper"

class BookTest < ActiveSupport::TestCase
  test "nullable ternary relation arguments work for both truthy and nil branches" do
    shelf = Shelf.create!(name: "Sci-Fi")
    Book.create!(shelf_id: shelf.id, title: "Dune")
    Book.create!(shelf_id: shelf.id, title: "Hyperion")

    assert_equal [2, 0, 2], Book.run_cases(shelf, true)
    assert_equal [0, 2, 0], Book.run_cases(shelf, false)
  end
end
"##,
        )
        .run_test("test/models/book_test.rb");
    run.assert_passes();
}

#[test]
fn loaded_array_paired_with_nil_or_relation_stays_reported() {
    let bad_book = r#"class Book < ApplicationRecord
  belongs_to :shelf

  def self.filter_ids(scope)
    return [] unless scope
    scope.where(title: "Dune").select(:id).map(&:id)
  end

  def self.bad_case(flag)
    shelf = Shelf.first
    filter_ids(flag ? shelf.books.to_a : shelf.books)
  end
end
"#;
    let errors = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APP_RECORD)
        .write("app/models/shelf.rb", SHELF_MODEL)
        .write("app/models/book.rb", bad_book)
        .check_errors();
    assert!(
        errors.iter().any(|e| e.contains("records passed as a relation")),
        "expected records passed as a relation error, got: {errors:?}"
    );
}
