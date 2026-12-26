//! An override on one STI subclass must not hide the predicates generated
//! on the parent from its other descendants.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    let mut app = emit_and_run::empty_app()
        .write("db/schema.rb", r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "widgets" do |t|
    t.string "type"
    t.boolean "completed", default: false
    t.string "title"
    t.boolean "pending"
  end
end
"#)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
        .write("app/models/gadget.rb", "class Gadget < Widget\n  def completed? = true\n  def title? = true\nend\n")
        .write("app/models/ordinary_widget.rb", "class OrdinaryWidget < Widget\nend\n")
        .write("app/models/probe.rb", r#"class Probe
  def self.completed? = true
  def self.own = Probe.try(:completed?)
  def self.promise = ActiveRecord::Promise.new(42).try(:pending?)

  def self.completed(record)
    record.try(:completed?)
  end

  def self.take(records)
    records.shift.try(:completed?)
  end

  def self.pending(record)
    record.try(:pending?)
  end

  def self.titled(record)
    record.try(:title?)
  end
end
"#)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n");

    // Five unrelated owners of completed?, four of pending? plus
    // ActiveRecord::Promise in the runtime, and just Widget for title?.
    let mut tables = String::new();
    for name in ["Book", "Task", "Note", "Part"] {
        let stem = name.to_lowercase();
        let pending = if name == "Part" { "" } else { "    t.boolean \"pending\"\n" };
        tables.push_str(&format!("  create_table \"{stem}s\" do |t|\n    t.boolean \"completed\"\n{pending}  end\n"));
        app = app.write(&format!("app/models/{stem}.rb"), &format!("class {name} < ApplicationRecord\nend\n"));
    }
    let widgets = "  create_table \"widgets\"";
    app.edit("db/schema.rb", widgets, &format!("{tables}{widgets}"))
}

pub const ASSERTIONS: &str = r#"raise "override" unless Probe.completed(Gadget.new(completed: false)) == true
raise "base" unless Probe.completed(Widget.new(completed: true)) == true
raise "sibling" unless Probe.completed(OrdinaryWidget.new(completed: true)) == true
raise "false" unless Probe.completed(OrdinaryWidget.new(completed: false)) == false
records = [Widget.new(completed: true), Widget.new(completed: false)]
raise "receiver evaluated twice" unless Probe.take(records) == true && records.size == 1
raise "nil" unless Probe.completed(nil).nil?
raise "unrelated" unless Probe.completed(Probe.new).nil?
raise "fifth owner" unless Probe.completed(Part.new(completed: false)) == false
raise "class method" unless Probe.own == true
raise "typed runtime" unless Probe.promise == false
raise "runtime name" unless Probe.pending(Probe.new).nil?
raise "pending" unless Probe.pending(Book.new(pending: true)) == true
raise "string" unless Probe.titled(OrdinaryWidget.new(title: "Draft")) == true
raise "blank" unless Probe.titled(OrdinaryWidget.new(title: "")) == false
"#;
