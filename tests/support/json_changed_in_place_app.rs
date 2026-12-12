//! The app `json_changed_in_place`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/station.rb", r##"class Station < ApplicationRecord
end
"##)
        .write("app/models/json_changed_in_place_probe.rb", r##"module JsonChangedInPlaceProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    s = Station.create!(name: "desk", paper: { "size" => "a4", "tray" => 1 })
    Station.where(id: s.id).update_all("paper = '{\"tray\": 1, \"size\": \"a4\"}'")
    s = Station.find(s.id)
    check("a read is no change", s.paper["size"] == "a4" && !s.changed?)
    s.paper["size"] = "letter"
    check("a mutation in place is a change", s.changed?)
    s.save!
    check("save writes it", Station.find(s.id).paper == { "size" => "letter", "tray" => 1 })
    check("nothing is pending after the save", !s.changed?)
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "stations", force: :cascade do |t|
    t.string "name"
    t.json "paper"
  end
end
"##)
}

pub const SCRIPT: &str = "JsonChangedInPlaceProbe.run\nputs \"probe passed\"\n";
