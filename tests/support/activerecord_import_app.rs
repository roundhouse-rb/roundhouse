//! The app and scripts `emit_and_run::activerecord_import` and its Spinel lane share. Every expected answer is
//! activerecord-import 2.3.0's own, from the same questions put to it over Active Record 8.1 on SQLite.

use super::emit_and_run;

const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    activerecord-import (2.3.0)\n      activerecord (>= 4.2)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  activerecord-import\n";

pub(crate) fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("Gemfile.lock", LOCK)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "teams", force: :cascade do |t|
    t.string "name"
  end
  create_table "tags", force: :cascade do |t|
    t.integer "team_id"
    t.string "name"
    t.integer "n", default: 7
    t.integer "kind", default: 0
    t.string "mood", default: "ok"
    t.json "meta"
    t.boolean "on", default: false
    t.date "day"
    t.integer "lock_version", default: 0
    t.datetime "created_at"
    t.datetime "updated_at"
    t.index ["team_id", "name"], unique: true
  end
  create_table "pets", force: :cascade do |t|
    t.string "type"
    t.string "name"
  end
  create_table "cats", force: :cascade do |t|
    t.string "name"
    t.string "state"
  end
  create_table "kits", force: :cascade do |t|
    t.string "name"
    t.decimal "price", precision: 8, scale: 2
    t.datetime "at"
  end
  create_table "logs", force: :cascade do |t|
    t.references "owner", null: false, type: :integer
    t.string "words"
  end
  create_table "slips", force: :cascade do |t|
    t.string "owner_id"
    t.string "state"
  end
  create_table "owners", id: :string, force: :cascade do |t|
  end
  create_table "fish", force: :cascade do |t|
    t.string "name"
    t.datetime "updated_at"
  end
end
"#,
        )
        .write("app/models/team.rb", "class Team < ApplicationRecord\n  has_many :tags\nend\n")
        .write("app/models/pet.rb", "class Pet < ApplicationRecord\nend\n")
        .write("app/models/dog.rb", "class Dog < Pet\nend\n")
        .write("app/models/cat.rb", "class Cat < ApplicationRecord\n  default_scope { where(state: \"live\") }\n  alias_attribute :status, :state\nend\n")
        .write("app/models/owner.rb", "class Owner < ApplicationRecord\nend\n")
        .write("app/models/slip.rb", "class Slip < ApplicationRecord\n  belongs_to :owner\n  default_scope { where(state: \"open\") }\n  after_initialize { raise \"no owner yet\" if owner_id.nil? }\nend\n")
        .write("app/models/words.rb", "class Words\n  def self.dump(value)\n    value.nil? ? nil : value.join(\"|\")\n  end\n\n  def self.load(text)\n    text.nil? ? [] : text.split(\"|\")\n  end\nend\n")
        .write("app/models/log.rb", "class Log < ApplicationRecord\n  belongs_to :owner, class_name: \"Team\"\n  serialize :words, coder: Words\nend\n")
        .write("app/models/kit.rb", "class Kit < ApplicationRecord\n  after_initialize { raise \"no name yet\" if name.nil? }\nend\n")
        .write("app/models/fish.rb", "class Fish < ApplicationRecord\n  default_scope { where(updated_at: nil) }\n  before_validation { self.name = \"v-#{name}\" }\n\n  def self.import(text)\n    \"own #{text}\"\n  end\nend\n")
        .write("app/models/loader.rb", "class Loader\n  def self.no_such_column\n    Tag.import([:team_id, :zip], [[1, \"x\"]], validate: false)\n  rescue ActiveRecord::Import::MissingColumnError => e\n    e.message\n  end\n\n  def self.pets\n    Dog.import([{ name: \"h\" }], { validate: false })\n    Fish.bulk_import([:name], [[\"z\"]], validate: false)\n    Fish.unscoped.delete_all\n    Dog.import([:name], [[\"r\"]])\n    Pet.import([Dog.new(name: \"q\")])\n    Pet.import([:name], [Dog.new(name: \"pl\")])\n    Cat.import([{ name: \"c\" }])\n    Cat.import([{ name: \"cs\", state: \"dead\" }])\n    Cat.import([:name], [Cat.new(name: \"cr\", state: \"dead\")])\n    Cat.import([:name, :status], [Cat.new(name: \"ca\", state: \"dead\")])\n    Kit.import([{ name: \"k1\", price: \"1.25\", at: Time.utc(2026, 1, 2, 3, 4, 5) }])\n    Kit.import([{ name: nil }], validate: false)\n    Log.import([{ owner_id: 3, words: [\"a\", \"b\"] }], validate: false)\n    Log.import([Log.new(words: [\"c\"])])\n    Slip.import([:owner_id], [Slip.new(owner_id: \"o\"), Slip.new(owner_id: \" \")]).failed_instances.length\n  end\nend\n")
        .write(
            "app/models/tag.rb",
            r#"class Tag < ApplicationRecord
  belongs_to :team
  enum :kind, { a: 0, b: 1 }
  enum :mood, { fine: "ok", bad: "ng" }
  validates :name, presence: true
  validates :name, uniqueness: true
  before_validation { throw :abort if name == "halt" }
  before_save { raise "a save callback ran" if name.to_s.start_with?("import") }

  def self.load_all(rows)
    import(rows, validate: false)
  end
end
"#,
        )
}

pub(crate) const RECORDS: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
team = Team.create!(name: "t")

good = Tag.new(team: team, name: "import1", kind: :b, mood: :bad, meta: { "a" => [1] }, on: true, day: Date.new(2026, 1, 2))
bad = Tag.new(team: team)
result = Tag.import([good, bad])
check "inserts", result.num_inserts, 1
check "ids", result.ids, []
check "failed", result.failed_instances.length, 1
check "messages", bad.errors.first, "Name can't be blank"
check "still new", good.new_record?, true
row = Tag.find_by(name: "import1")
check "enum", [row.kind, row.mood], ["b", "bad"]
check "json", row.meta, { "a" => [1] }
check "bool and default", [row.on, row.n], [true, 7]
check "date", row.day.to_s, "2026-01-02"
check "stamped", row.created_at.nil?, false

check "uniqueness is skipped", Tag.import([Tag.new(team: Team.create!(name: "u"), name: "import1")]).num_inserts, 1
check "the key alone decides", Tag.import([Tag.new(team_id: 999, name: "import2")]).failed_instances.length, 0
check "a zero key is one", Tag.import([Tag.new(team_id: 0, name: "import0")]).failed_instances.length, 0
unsaved = Tag.new(team: Team.new(name: "new"), name: "import3")
Tag.import([unsaved])
check "an unsaved parent", unsaved.errors.first, "Team must exist"
Tag.import([Tag.new(team: team, name: "halt")])
check "an aborted before_validation", Tag.where(name: "halt").count, 1

before = Tag.count
raised = begin
  Tag.import!([Tag.new(team: team, name: "import4"), Tag.new(team: team)], validate: false)
  "nothing"
rescue ActiveRecord::RecordInvalid => e
  e.message
end
check "import!", raised, "Validation failed: Name can't be blank"
check "import! writes none", Tag.count, before
check "all_or_none", Tag.import([Tag.new(team: team, name: "import5"), Tag.new(team: team)], all_or_none: true).num_inserts, 0
check "empty", Tag.import([]).num_inserts, 0
check "a model's own call", Tag.load_all([Tag.new(team: team, name: nil)]).num_inserts, 1
check "batches", Tag.import((1..5).map { |i| Tag.new(team: team, name: "importb#{i}") }, batch_size: 2).num_inserts, 3
"##;

pub(crate) const CONFLICTS: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
team = Team.create!(name: "t")
Tag.create!(team: team, name: "k", n: 1)
fresh = -> { Tag.new(team: team, name: "k", n: 9, kind: :b) }
read = -> { row = Tag.find_by(name: "k"); [row.n, row.kind, row.lock_version] }

Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name], columns: [:n] })
check "an array", read.call, [9, "a", 1]
Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name], columns: { n: :kind } })
check "a hash", read.call, [1, "a", 2]
Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name], columns: :all })
check "all", read.call, [9, "b", 3]
Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name], columns: "n = tags.n + excluded.n" })
check "sql", read.call, [18, "b", 3]
Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name], columns: [:n], condition: "tags.n > 100" })
check "a condition", read.call, [18, "b", 3]
Tag.import([fresh.call], validate: false, on_duplicate_key_update: { conflict_target: [:team_id, :name] })
check "no columns: updated_at alone", read.call, [18, "b", 4]
Tag.import([fresh.call], validate: false, on_duplicate_key_ignore: true)
check "ignored", read.call, [18, "b", 4]

row = Tag.find_by(name: "k")
row.n = 33
Tag.import([row], on_duplicate_key_update: [:n])
check "a loaded record, by its key", read.call, [33, "b", 5]
taken = begin
  Tag.import([fresh.call], validate: false)
  "nothing"
rescue ActiveRecord::RecordNotUnique
  "not unique"
end
check "a conflict nothing handles", taken, "not unique"
"##;

pub(crate) const ROWS: &str = r##"def check(what, got, want)
  raise "#{what}: #{got.inspect}, want #{want.inspect}" unless got == want
end
team = Team.create!(name: "t")
Tag.import([{ team_id: team.id, name: "h1", kind: "b", day: "2026-01-03", meta: { "b" => 1 } }, { team_id: team.id, name: nil, kind: "a", day: nil, meta: nil }])
row = Tag.find_by(name: "h1")
check "a hash is cast", [row.kind, row.day.to_s, row.n, row.meta], ["b", "2026-01-03", 7, { "b" => 1 }]
check "an invalid hash is left out", Tag.count, 1
Tag.import([:team_id, :name], [[team.id, "c1"], [team.id, "c2"]])
check "rows", Tag.where(name: ["c1", "c2"]).count, 2
Tag.import([:team_id, :name], [Tag.new(team: team, name: "c3", n: 55)])
check "only the named columns", Tag.find_by(name: "c3").n, 7
Tag.import([Tag.new(team: team, name: "c4")], timestamps: false)
check "timestamps: false", Tag.find_by(name: "c4").created_at, nil
extra = begin
  Tag.import([{ name: "a" }, { name: "b", n: 1 }])
  "nothing"
rescue ArgumentError => e
  e.message.lines.first.strip
end
check "keys differ", extra, "Hash key mismatch."
check "no such column", Loader.no_such_column, "Missing column for value <zip> at index 1"

Loader.pets
check "a subclass's type", Pet.order(:id).map { |pet| [pet.name, pet[:type]] }, [["h", "Dog"], ["r", "Dog"], ["q", "Dog"], ["pl", nil]]
Fish.bulk_import([:name], [["r"]])
Fish.bulk_import([Fish.new(name: "m")])
check "a row as given, a record as validated", Fish.unscoped.order(:id).map { |f| [f.name, f.updated_at.nil?] }, [["r", false], ["v-m", false]]
check "the model's own import", Fish.import("t"), "own t"
check "a default scope's columns", Cat.unscoped.order(:id).map { |cat| [cat.name, cat.state] }, [["c", "live"], ["cs", "dead"], ["cr", "live"], ["ca", "dead"]]
check "a blank text key is none, and a scope's value needs no record", [Slip.unscoped.count, Slip.unscoped.where(state: "open").count], [1, 1]
Tag.import([{ team_id: team.id, name: "e1", kind: "b", mood: "bad" }, { team_id: team.id, name: "e2", kind: 1, mood: "ng" }], validate: false)
check "a label or its stored value", Tag.where(name: ["e1", "e2"]).order(:name).map { |tag| [tag.kind, tag.mood] }, [["b", "bad"], ["b", "bad"]]
check "a coder of the app's own, and a reference left unset", Log.all.map { |log| [log.owner_id, log.words] }, [[3, ["a", "b"]]]
kit = Kit.find_by(name: "k1")
check "values cast, and there before after_initialize", [kit.price.to_f, kit.at.utc.to_s, Kit.count], [1.25, "2026-01-02 03:04:05 UTC", 2]
"##;
