//! The app `json_update_columns`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/profile.rb", r##"class Profile < ApplicationRecord
end
"##)
        .write("app/models/json_update_columns_probe.rb", r##"module JsonUpdateColumnsProbe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    p = Profile.create!(name: "a", settings: { "theme" => "light" })
    p = Profile.find(p.id)
    p.settings["theme"] = "dark"
    check("a mutation in place is a change", p.changed?)
    p.update_columns(settings: p.settings)
    check("update_columns forgets it", !p.changed?)
    check("the row holds it", Profile.find(p.id).settings == { "theme" => "dark" })
    p.update!(name: "b")
    check("a later update! writes only name", p.saved_changes.keys == ["name"])
    p.settings["theme"] = "plain"
    p.clear_attribute_changes(["settings"])
    check("clear_attribute_changes forgets an in-place change", !p.changed?)
    p.update!(name: "c")
    check("and the save leaves the row", Profile.find(p.id).settings == { "theme" => "dark" })
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "profiles", force: :cascade do |t|
    t.string "name"
    t.json "settings"
  end
end
"##)
}

pub const SCRIPT: &str = "JsonUpdateColumnsProbe.run\nputs \"probe passed\"\n";
