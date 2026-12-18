//! `enum …, validate: true` over an Integer mapping, and `validate:` with
//! options, keep the enum.
//!
//! `validate: true` is modeled for String-valued mappings only (an
//! Integer column can't hold the unknown label the writer keeps for the
//! inclusion check). Any other `validate:` used to fail the whole enum
//! declaration, so the model lost its reader, predicates, scopes and the
//! plural class method (`Ticket.priorities`), and a call site such as
//! `Ticket.priorities.key(n)` stopped compiling. The enum is emitted as it
//! was before `validate:` was modeled, and the option is reported as a
//! warning. The Spinel side is `tests/enum_validate_integer_spinel.rs`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

fn app(validate: &str) -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"tickets\", force: :cascade do |t|\n    t.string \"name\"\n    t.integer \"priority\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write(
            "app/models/ticket.rb",
            &format!(
                "class Ticket < ApplicationRecord\n  enum :priority, {{ high: 0, medium: 1, low: 2 }}, {validate}\n\n  def priority_label(n)\n    Ticket.priorities.key(n)\n  end\nend\n"
            ),
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

const SCRIPT: &str = r#"
t = Ticket.create!(name: "a", priority: :medium)
raise "reader #{t.priority.inspect}" unless t.priority == "medium"
raise "predicate" unless t.medium? && !t.high?
raise "plural #{Ticket.priorities.inspect}" unless Ticket.priorities["low"] == 2
raise "key #{t.priority_label(2).inspect}" unless t.priority_label(2) == "low"
raise "scope #{Ticket.medium.count}" unless Ticket.medium.count == 1
t.high!
raise "bang #{t.priority.inspect}" unless Ticket.find(t.id).priority == "high"
puts "enum kept"
"#;

#[test]
fn integer_enum_with_validate_true_keeps_its_methods() {
    let (emitted, errors) = app("validate: true").emit(BuildTarget::Spinel);
    let model = std::fs::read_to_string(emitted.join("app/models/ticket.rb")).expect("ticket.rb emitted");
    assert!(model.contains("def self.priorities"), "the plural class method must be emitted:\n{model}\n{errors:?}");
    assert!(model.contains("def medium?"), "the predicates must be emitted:\n{model}");
}

#[test]
fn integer_enum_with_validate_true_runs() {
    app("validate: true").run_ruby(SCRIPT).assert_passes();
}

#[test]
fn enum_with_validate_options_runs() {
    app("validate: { allow_nil: true }").run_ruby(SCRIPT).assert_passes();
}
