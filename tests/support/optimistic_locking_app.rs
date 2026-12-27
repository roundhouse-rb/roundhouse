//! The app and script `emit_and_run::optimistic_locking` and its Spinel lane share. Every expected answer is Rails 8.1's,
//! from the same steps run over Active Record on SQLite.

use super::emit_and_run;

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "docs", force: :cascade do |t|
    t.string "name"
    t.integer "n", default: 0
    t.integer "lock_version", default: 0
    t.datetime "seen_at"
    t.datetime "updated_at"
  end
  create_table "plains", force: :cascade do |t|
    t.integer "n"
    t.integer "lock_version", default: 0
  end
  create_table "notes", force: :cascade do |t|
    t.integer "n"
    t.integer "revision"
  end
  create_table "papers", force: :cascade do |t|
    t.integer "n"
    t.integer "revision", default: 0
    t.integer "lock_version", default: 0
  end
  create_table "looses", force: :cascade do |t|
    t.integer "n"
    t.integer "lock_version", default: 0
  end
end
"#,
        )
        .write("app/models/doc.rb", "class Doc < ApplicationRecord\n  alias_attribute :visited, :seen_at\n\n  def see = touch(:seen_at)\n  def visit = touch(:visited)\nend\n")
        .write("app/models/plain.rb", "class Plain < ApplicationRecord\n  self.lock_optimistically = false\nend\n")
        .write("app/models/paper.rb", "class Paper < ApplicationRecord\n  self.locking_column = \"revision\"\nend\n")
        .write("app/models/loose.rb", "class Loose < Unlocked\nend\n")
        .write("app/models/unlocked.rb", "class Unlocked < ApplicationRecord\n  self.abstract_class = true\n  self.lock_optimistically = false\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  self.locking_column = :revision\nend\n")
}

pub(crate) const SCRIPT: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
def stale
  yield
  "nothing"
rescue ActiveRecord::StaleObjectError => e
  e.message
end
doc = Doc.create!(name: "a")
version = -> { Doc.find(doc.id).lock_version }

doc.update!(n: 1)
check "a save moves it", [doc.lock_version, version.call], [1, 1]
doc.save!
check "a save with nothing to write", version.call, 1
one = Doc.find(doc.id)
two = Doc.find(doc.id)
one.update!(n: 2)
check "a stale update", stale { two.update!(n: 3) }, "Attempted to update a stale object: Doc."
check "it wrote nothing, and kept its version", [Doc.find(doc.id).n, two.lock_version, two.n], [2, 1, 3]
two.reload
two.update!(n: 4)
check "after a reload", [Doc.find(doc.id).n, version.call], [4, 3]
check "a stale destroy", stale { one.destroy }, "Attempted to destroy a stale object: Doc."
check "the row is there", Doc.count, 1
held = Doc.find(doc.id)
held.lock_version = 1
check "a version a form sent back", stale { held.update!(n: 5) }, "Attempted to update a stale object: Doc."

row = Doc.find(doc.id)
row.touch
check "touch", [row.lock_version, version.call, row.changed?], [4, 4, false]
row.update_columns(n: 6)
check "update_columns", [Doc.find(doc.id).n, version.call], [6, 4]
row.increment!(:n)
check "increment!", [row.lock_version, version.call, row.changed?], [5, 5, false]
Doc.update_counters(doc.id, n: 1)
check "update_counters", version.call, 6
Doc.update_all(n: 1)
check "update_all with a hash", version.call, 7
Doc.update_all("n = 2")
check "update_all with SQL", version.call, 7
Doc.update_all(n: 1, lock_version: 50)
check "update_all naming it", version.call, 50
Doc.touch_all
check "touch_all", version.call, 51
copy = Doc.find(doc.id).dup
copy.save!
check "a copy starts over", copy.lock_version, 0

empty = begin
  Doc.update_all({})
rescue ArgumentError => e
  e.message
end
check "update_all with nothing", [empty, version.call], ["Empty list of attributes to change", 51]
kept = Doc.find(doc.id)
Doc.find(doc.id).update!(n: 9)
check "update_columns of a stale record", [kept.update_columns(n: 5), kept.update_column(:n, 5), Doc.find(doc.id).n], [false, false, 9]
back = Doc.find(doc.id)
back.lock_version = 0
check "a version assigned before update_columns", [back.update_columns(n: 5), Doc.find(doc.id).n], [false, 9]
alone = Doc.find(doc.id)
alone.lock_version -= 1
check "a stale version and nothing else", stale { alone.save! }, "Attempted to update a stale object: Doc."
rolled = Doc.find(doc.id)
Doc.transaction do
  rolled.update!(n: 6)
  raise ActiveRecord::Rollback
end
check "a rolled back save keeps the version it moved to, as Rails does", stale { rolled.update!(n: 7) }, "Attempted to update a stale object: Doc."
part = begin
  Doc.select(:id, :n).find(doc.id).update!(n: 8)
rescue ActiveModel::MissingAttributeError
  "missing"
end
check "a version that was not loaded", part, "missing"

seen = Doc.create!(name: "a")
late = Doc.find(seen.id)
seen = Doc.find(seen.id)
seen.name = "b"
seen.see
now = Doc.find(seen.id)
check "touch of a column", [now.lock_version, seen.lock_version, now.name, now.seen_at.nil?, seen.changed, seen.saved_changes.keys.sort], [1, 1, "a", false, ["name"], ["lock_version", "seen_at", "updated_at"]]
check "a stale touch of a column", stale { late.see }, "Attempted to touch a stale object: Doc."
check "it kept its version", [late.lock_version, late.changed.sort], [0, ["seen_at", "updated_at"]]
seen.save!
check "a save after it", [Doc.find(seen.id).name, seen.lock_version], ["b", 2]
seen.visit
check "touch by another name", [seen.changed, seen.saved_changes.keys.sort, Doc.find(seen.id).lock_version], [[], ["lock_version", "seen_at", "updated_at"], 3]

Plain.create!(n: 1)
a = Plain.first
b = Plain.first
a.update!(n: 2)
b.update!(n: 3)
check "locking off", [Plain.first.n, Plain.first.lock_version], [3, 0]

note = Note.create!(n: 1)
c = Note.find(note.id)
d = Note.find(note.id)
c.update!(n: 2)
check "a column of its own, NULL at first", [Note.find(note.id).revision, stale { d.update!(n: 3) }], [1, "Attempted to update a stale object: Note."]
paper = Paper.create!(n: 1)
paper.update!(n: 2)
check "the declared column, not the usual one", [paper.revision, paper.lock_version], [1, 0]
Loose.create!(n: 1)
first = Loose.first
second = Loose.first
first.update!(n: 2)
second.update!(n: 3)
Loose.update_all(n: 4)
check "a parent's switch", [Loose.first.n, Loose.first.lock_version], [4, 0]

Doc.find(doc.id).destroy
check "a fresh destroy", Doc.where(id: doc.id).count, 0
"##;
