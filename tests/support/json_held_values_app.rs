//! The app `json_held_values`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub fn app(store: bool) -> emit_and_run::Overlay {
    let declare = if store { "  serialize :meta, coder: JSON\n  store :prefs, coder: JSON\n" } else { "  serialize :meta, coder: JSON\n" };
    let prefs = if store {
        r##"    n = Note.find(Note.create!(name: "s", prefs: { "tags" => ["x"] }).id)
    n.prefs[:tags] << "y"
    check("a store's Array changed in place is a change", n.changed == ["prefs"])
    n.save!
    check("save writes it", Note.find(n.id).prefs[:tags] == ["x", "y"])
    z = Note.find(Note.create!(name: "z").id)
    z.prefs[:a] = 1
    z.reload
    check("reload over NULL drops an unsaved change", z.prefs == {} && !z.changed?)
"##
    } else {
        ""
    };
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/note.rb", &format!("class Note < ApplicationRecord\n{declare}end\n"))
        .write("app/models/json_held_values_probe.rb", &format!(r##"module JsonHeldValuesProbe
  def self.check(label, ok)
    raise "#{{label}} differs from Rails" unless ok
  end

  def self.run
    n = Note.create!(name: "a", meta: {{ "tags" => ["x"] }}, data: {{ "tags" => ["x"] }})
    n = Note.find(n.id)
    check("a read is no change", n.data["tags"] == ["x"] && n.meta["tags"] == ["x"] && !n.changed?)
    n.meta["tags"] << "y"
    n.data["tags"] << "y"
    check("Arrays changed in place are changes", n.changed == ["meta", "data"])
    n.save!
    check("nothing is pending after the save", !n.changed?)
    r = Note.find(n.id)
    check("save writes them", r.meta["tags"] == ["x", "y"] && r.data["tags"] == ["x", "y"])
    r.data["tags"] << "z"
    r.reload
    check("reload drops an unsaved change", r.data["tags"] == ["x", "y"] && !r.changed?)
    held = r.meta
    r.meta = {{ "tags" => [] }}
    held["tags"] << "late"
    r.save!
    check("a value the attribute replaced is not written", Note.find(r.id).meta == {{ "tags" => [] }})
    fresh = Note.new(name: "b", data: {{}})
    fresh.data["k"] = 1
    fresh.save!
    check("an insert writes a change in place", Note.find(fresh.id).data == {{ "k" => 1 }})
{prefs}  end
end
"##))
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "notes", force: :cascade do |t|
    t.string "name"
    t.text "meta"
    t.json "data"
    t.text "prefs"
  end
end
"##)
}

pub const SCRIPT: &str = "JsonHeldValuesProbe.run\nputs \"probe passed\"\n";
