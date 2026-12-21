//! The Spinel side of `tests/enum_validate_integer.rs`: an Integer-mapped
//! enum with `validate: true` keeps its reader, predicates, scopes and
//! plural class method on the native binary. Needs a Spinel compiler, so
//! `#[ignore]`d; CI runs it with `--ignored` (`scripts/ci-plan.py`'s
//! `SPINEL_TESTS`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn integer_enum_with_validate_true_keeps_its_methods_on_spinel() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"tickets\", force: :cascade do |t|\n    t.string \"name\"\n    t.integer \"priority\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/ticket.rb",
            "class Ticket < ApplicationRecord\n  enum :priority, { high: 0, medium: 1, low: 2 }, validate: true\n\n  def priority_label(n)\n    Ticket.priorities.key(n)\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .run_spinel_with_db(
            r#"
t = Ticket.create!(name: "a", priority: :medium)
raise "reader #{t.priority.inspect}" unless t.priority == "medium"
raise "predicate" unless t.medium? && !t.high?
raise "plural #{Ticket.priorities.inspect}" unless Ticket.priorities["low"] == 2
raise "key #{t.priority_label(2).inspect}" unless t.priority_label(2) == "low"
raise "scope #{Ticket.medium.count}" unless Ticket.medium.count == 1
t.high!
raise "bang #{t.priority.inspect}" unless Ticket.find(t.id).priority == "high"
raise "unknown label" if Ticket.new(priority: "bogus").valid?
raise "unknown value" if Ticket.new(priority: 9).valid?
raise "known value" unless Ticket.new(priority: 1).valid?
puts "enum kept"
"#,
        )
        .assert_passes();
}
