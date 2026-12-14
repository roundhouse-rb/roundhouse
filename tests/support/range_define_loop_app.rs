//! The app behind the Integer Range loop contract: a class-body
//! `(1..3).each do |i| define_method("label_#{i}") … end` unrolled into
//! one `def` per element. The probe's answers are ActiveRecord 8.1.4.1's
//! for the same model. Shared by the Ruby lane (emit_and_run) and the
//! Spinel lane (spinel_toolchain).

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/gauge.rb", r##"class Gauge < ApplicationRecord
  (1..3).each do |i|
    define_method("label_#{i}") do
      "#{name}-#{i}"
    end

    define_method("copy_label_into_note_#{i}") do
      self.class.where(id: id).update_all("note": send("label_#{i}"))
    end

    define_method("stamp_slot_#{i}") do
      self.class.where(id: id).update_all("slot_#{i}": send("label_#{i}"))
    end
  end

  (1...3).each do |slot|
    define_method("slot_key_#{slot}") do
      { "slot_#{slot}": slot * 10 }.keys.first
    end
  end
end
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    g = Gauge.create!(name: "g")
    check("inclusive range", g.label_1 == "g-1" && g.label_3 == "g-3")
    check("range end", !g.respond_to?(:label_4) && !g.respond_to?(:label_0))
    g.copy_label_into_note_2
    check("send named by the key", g.reload.note == "g-2")
    g.stamp_slot_3
    g.reload
    check("column named by the key", g.slot_3 == "g-3" && g.slot_1.nil?)
    check("exclusive range", g.slot_key_1 == :slot_1 && g.slot_key_2 == :slot_2 && !g.respond_to?(:slot_key_3))
  end
end
"##)
        .write("db/schema.rb", r#"ActiveRecord::Schema.define do
  create_table "gauges", force: :cascade do |t|
    t.string "name"
    t.string "note"
    t.string "slot_1"
    t.string "slot_2"
    t.string "slot_3"
  end
end
"#)
}
