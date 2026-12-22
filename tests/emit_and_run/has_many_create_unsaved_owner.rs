//! `owner.<has_many>.create!` on an owner not yet saved raises `ActiveRecord::RecordNotSaved`, as Rails does, instead
//! of saving the owner through the record's `belongs_to` and then the record. Directly and through a local reader.

use super::emit_and_run;

#[test]
fn a_has_many_create_on_an_unsaved_owner_is_refused() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\n  create_table :boards do |t|\n    t.string :name\n  end\n  create_table :cards do |t|\n    t.integer :board_id\n    t.string :title\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  has_many :cards\n\n  def stage(title)\n    cards.build(title: title)\n  end\n\n  def make(title)\n    cards.create!(title: title)\n  end\n\n  def make_local(title)\n    rel = cards\n    rel.create!(title: title)\n  end\nend\n",
        )
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  belongs_to :board, optional: true\nend\n")
        .write(
            "test/models/board_test.rb",
            r#"require "test_helper"

class BoardTest < ActiveSupport::TestCase
  test "create on an unsaved owner is refused" do
    b = Board.new(name: "n")
    assert_raises(ActiveRecord::RecordNotSaved) { b.make("z") }
    assert_raises(ActiveRecord::RecordNotSaved) { b.make_local("w") }
    assert_equal 0, Card.count
    assert_equal 0, Board.count
  end

  test "create on a saved owner makes the record" do
    b = Board.create!(name: "s")
    b.make("y")
    assert_equal 1, Card.where(board_id: b.id).count
  end
end
"#,
        )
        .run_test("test/models/board_test.rb")
        .assert_passes();
}
