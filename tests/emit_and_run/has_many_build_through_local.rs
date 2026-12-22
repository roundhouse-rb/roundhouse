//! A has_many reader kept in a local before `build` (`rel = cards; rel.build(...)`): the record is held and saved
//! with its owner, new or persisted, as Rails saves it. The hold hook was made only for a direct `cards.build`, so a
//! new owner raised NotImplementedError and a persisted one never saved the child.

use super::emit_and_run;

#[test]
fn a_build_through_a_local_reader_is_saved_with_its_owner() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\n  create_table :boards do |t|\n    t.string :name\n  end\n  create_table :cards do |t|\n    t.integer :board_id\n    t.string :title\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/board.rb", "class Board < ApplicationRecord\n  has_many :cards\n\n  def stage_local(title)\n    rel = cards\n    rel.build(title: title)\n  end\nend\n")
        .write("app/models/card.rb", "class Card < ApplicationRecord\n  belongs_to :board\nend\n")
        .write("test/models/probe_test.rb", r#"require "test_helper"

class ProbeTest < ActiveSupport::TestCase
  test "a new owner saves the built record" do
    b = Board.new(name: "n")
    b.stage_local("x")
    b.save!
    assert_equal 1, Card.count
    assert_equal b.id, Card.first.board_id
  end

  test "a persisted owner saves the built record" do
    b = Board.create!(name: "p")
    b.stage_local("y")
    b.save!
    assert_equal 1, Card.where(board_id: b.id).count
  end
end
"#).run_test("test/models/probe_test.rb").assert_passes();
}
