//! `owner.<has_many>.delete_all` as Rails' `delete_or_nullify_all_records`: the rows are deleted only for an
//! association `dependent: :destroy` or `:delete_all`; every other one has its foreign key set to NULL and its rows
//! kept. The seeded relation deleted the rows for all of them.

use super::emit_and_run;

#[test]
fn a_has_many_delete_all_nullifies_unless_dependent_deletes() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table :boards do |t|\n    t.string :name\n  end\n  create_table :cards do |t|\n    t.integer :board_id\n    t.string :title\n  end\n  create_table :stickers do |t|\n    t.integer :board_id\n  end\n  create_table :pins do |t|\n    t.integer :board_id\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  has_many :cards\n  has_many :stickers, dependent: :destroy\n  has_many :pins, dependent: :nullify\n\n  def clear_all\n    cards.delete_all\n    stickers.delete_all\n    pins.delete_all\n  end\nend\n",
        )
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  belongs_to :board, optional: true\nend\n")
        .write("app/models/sticker.rb", "class Sticker < ApplicationRecord\n  belongs_to :board, optional: true\nend\n")
        .write("app/models/pin.rb", "class Pin < ApplicationRecord\n  belongs_to :board, optional: true\nend\n")
        .write(
            "test/models/board_test.rb",
            r#"require "test_helper"

class BoardTest < ActiveSupport::TestCase
  test "delete_all nullifies unless the association deletes" do
    b = Board.create!(name: "b")
    other = Board.create!(name: "o")
    2.times { Card.create!(board_id: b.id, title: "x") }
    Card.create!(board_id: other.id, title: "kept")
    Sticker.create!(board_id: b.id)
    Pin.create!(board_id: b.id)
    b.clear_all
    assert_equal 3, Card.count
    assert_equal 2, Card.where(board_id: nil).count
    assert_equal 1, Card.where(board_id: other.id).count
    assert_equal 0, Sticker.count
    assert_equal 1, Pin.where(board_id: nil).count
  end
end
"#,
        )
        .run_test("test/models/board_test.rb")
        .assert_passes();
}
