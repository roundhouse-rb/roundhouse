//! An STI subclass that declares its model's `belongs_to` again with `optional: true`. Rails keeps the model's
//! validation, so the declaration changes nothing; the answers are ActiveRecord 8.1.4.1's.

use super::emit_and_run;

fn app(subclass: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/ticket.rb", "class Ticket < ApplicationRecord\nend\n")
        .write("app/models/item.rb", "class Item < ApplicationRecord\n  belongs_to :ticket\n  belongs_to :user, class_name: \"Ticket\", optional: true\n  belongs_to :holder, class_name: \"Ticket\", foreign_key: :user_id, optional: true\n  belongs_to :counted, class_name: \"Ticket\", counter_cache: :items_count, optional: true\nend\n")
        .write("app/models/date_item.rb", subclass)
        .write(
            "app/models/probe.rb",
            r##"module Probe
  def self.check(label, got, want)
    raise "#{label}: #{got.inspect}, Rails #{want.inspect}" unless got == want
  end

  def self.run
    item = DateItem.new
    check("the model's check stays", [item.valid?, item.errors.full_messages], [false, ["Ticket must exist"]])
    ticket = Ticket.create!(name: "t")
    item = DateItem.create!(ticket: ticket)
    check("read back", [Item.find(item.id).ticket == ticket, DateItem.first.ticket.name], [true, "t"])
    item.update!(user: Ticket.create!(name: "u"))
    check("another class under the default key", [item.user_id == Ticket.last.id, DateItem.find(item.id).user.name], [true, "u"])
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"tickets\", force: :cascade do |t|\n    t.string \"name\"\n    t.integer \"items_count\", default: 0\n  end\n  create_table \"items\", force: :cascade do |t|\n    t.integer \"ticket_id\"\n    t.integer \"user_id\"\n    t.integer \"counted_id\"\n    t.string \"type\"\n  end\nend\n",
        )
}

const REDECLARED: &str = "class DateItem < Item\n  belongs_to :ticket, optional: true\n  belongs_to :user, class_name: \"Ticket\", foreign_key: :user_id, optional: true\nend\n";

#[test]
fn a_subclass_redeclaring_an_association_as_optional_runs() {
    let run = app(REDECLARED).run_ruby("Probe.run\nputs \"probe passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// Without `optional: true` the subclass has a check of its own; with another key or class, written or Rails' default
/// for the name, it is another association; and the model's counter cache is not the subclass's.
#[test]
fn a_redeclaration_that_changes_something_is_reported() {
    for line in ["belongs_to :user, class_name: \"Ticket\"", "belongs_to :ticket, foreign_key: :user_id, optional: true", "belongs_to :other, class_name: \"Ticket\", optional: true",
        "belongs_to :user, optional: true", "belongs_to :holder, class_name: \"Ticket\", optional: true", "belongs_to :counted, class_name: \"Ticket\", optional: true"] {
        let errors = app(&format!("class DateItem < Item\n  {line}\nend\n")).check_errors();
        assert!(errors.iter().any(|e| e.contains("a subclass of a model")), "{line}: {errors:#?}");
    }
}
