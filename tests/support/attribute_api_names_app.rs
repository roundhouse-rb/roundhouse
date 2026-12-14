//! Shared by `emit_and_run::attribute_api_attribute_names` (ruby) and `spinel_toolchain::attribute_api_attribute_names`.
//! A name an `attribute` declaration adds beyond the table's columns is one of the record's attributes, as Rails
//! answers it: `[]`, `has_attribute?`, `attribute_names`, `attributes` (its `id` too), `serializable_hash` and `as_json` (whole and
//! `only:`) all hold it, a declared default applied on that read, an abstract parent's
//! declaration among them; `[]` and `attributes` read past a model's own reader, as Rails reads storage. The expected values are ActiveRecord 8.1.4.1's.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n  TIER = \"app\"\n  attribute :origin, :string\n  attribute :tier, :string, default: \"base\"\n\n  def tier\n    TIER\n  end\nend\n")
        .write(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n  validates :author_id, numericality: true, allow_nil: true\n\n  def cloned_numeric\n    c = clone\n    c.author_id = \"abc\"\n    [c.valid?, valid?]\n  end\n  attribute :note, :string\n  attribute :flag, :boolean, default: true\n  attribute :nick, :string\n  attribute :seen_at, :datetime\n\n  def nick\n    self[:nick].to_s + \"!\"\n  end\n\n  def only_json\n    as_json(only: [:title, :note, :flag])\n  end\n\n  def seen_json\n    as_json(only: [:seen_at])\n  end\nend\n",
        )
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  attribute :stamp, :string\n  attribute :ab, :string, default: \"x\"\n\n  def ab\n    self[:ab]\n  end\n\n  def __stored_ab\n    \"m\"\n  end\n  attribute :ab_, :string, default: \"y\"\n\n  def ab_\n    self[:ab_]\n  end\n  attribute :count, :integer\n  attribute :score, :integer, default: \"7\"\n  attr_writer :score\n\n  def score\n    self[:score]\n  end\n  attribute :nick2, :string, default: \"anon\"\n  attr_writer :nick2\n\n  def nick2\n    self[:nick2]\n  end\n  attribute :handle, :string, default: \"anon\"\n\n  def handle\n    self[:handle]\n  end\n\n  def cloned\n    self[:nick2] = \"old\"\n    self.count = 1\n    c = clone\n    c[:nick2] = \"new\"\n    c.count = 2\n    d = dup\n    d.count = 9\n    [self[:nick2], c[:nick2], count, c.count, d.count, count]\n  end\n\n  def __stored_handle\n    \"custom\"\n  end\n\n  def stamp\n    @stamp_reads = (@stamp_reads || 0) + 1\n    @stamp_reads == 1 ? \"r1\" : nil\n  end\n\n  def as_json(options = {})\n    super(only: [:stamp])\n  end\n\n  def stamp_json\n    as_json\n  end\nend\n")
        .write("app/models/tagged.rb", "class Tagged < ApplicationRecord\n  self.abstract_class = true\n  LABEL = \"parent\"\n  module Labels\n    DEFAULT = \"parent\"\n  end\n  attribute :region, :string\n  attribute :badge, :string\n  attribute :hue, :string\n  attribute :tone, :string\n  attribute :shade, :string, default: \"dflt\"\n\n  def shade\n    LABEL\n  end\n\n  def tone\n    defined?(LABEL) ? LABEL : \"none\"\n  end\n\n  def hue\n    Labels::DEFAULT\n  end\n\n  def region\n    \"parent\"\n  end\n\n  def badge\n    LABEL\n  end\nend\n")
        .write("app/models/pad.rb", "class Pad < Tagged\n  attr_reader :region\nend\n")
        .write("app/models/card.rb", "class Card < Tagged\n  LABEL = \"child\"\n\n  module Labels\n    DEFAULT = \"child\"\n  end\nend\n")
        .write("app/models/memo.rb", "class Memo < Tagged\nend\n")
        .write("app/models/prefixed.rb", "class Prefixed < Tagged\n  self.abstract_class = true\n  PREFIX = \"B:\"\n\n  def badge=(value)\n    @last_badge = PREFIX + value\n  end\n\n  def last_badge\n    @last_badge\n  end\nend\n")
        .write("app/models/sleeve.rb", "class Sleeve < Prefixed\nend\n")
        .write("app/models/stamp.rb", "class Stamp < Tagged\n  def badge=(value)\n    @badge_written = value\n  end\nend\n")
        .write(
            "app/models/attribute_api_names_probe.rb",
            r##"module AttributeApiNamesProbe
  def self.check(label, actual, expected)
    raise "#{label}: #{actual.inspect}, Rails answers #{expected.inspect}" unless actual == expected
  end

  def self.run
    a = Article.create!(author_id: 1, title: "T", status: "s", byline: "b")
    a.note = "n"
    a.nick = "x"
    a.seen_at = Time.utc(2024, 1, 1)
    check("as_json keys", a.as_json.keys.sort, ["author_id", "byline", "flag", "id", "nick", "note", "origin", "seen_at", "status", "tier", "title"])
    check("as_json only", a.only_json, { "title" => "T", "note" => "n", "flag" => true })
    check("[] note", a[:note], "n")
    check("[] flag", a[:flag], true)
    check("has_attribute?", a.has_attribute?(:note), true)
    check("attribute_names", a.attribute_names.sort, ["author_id", "byline", "flag", "id", "nick", "note", "origin", "seen_at", "status", "tier", "title"])
    check("attributes note", a.attributes["note"], "n")
    check("attributes keys", a.attributes.keys.sort, ["author_id", "byline", "flag", "id", "nick", "note", "origin", "seen_at", "status", "tier", "title"])
    check("attributes id", a.attributes["id"], a.id)
    check("serializable_hash flag", a.serializable_hash["flag"], true)
    check("own reader", a.nick, "x!")
    check("[] past an own reader", a[:nick], "x")
    check("attributes past an own reader", a.attributes["nick"], "x")
    check("datetime as_json", a.seen_json, { "seen_at" => "2024-01-01T00:00:00.000Z" })
    check("as_json through an own reader", a.as_json["nick"], "x!")
    m = Memo.new
    check("a parent's own reader", [m.region, m.attribute_names.sort, m.has_attribute?(:hue)], ["parent", ["badge", "body", "hue", "id", "origin", "region", "shade", "tier", "tone"], true])
    check("a parent-read attribute's storage", [m[:badge], m.attributes["badge"], m.badge], [nil, nil, "parent"])
    check("a parent-read attribute beside the child's writer", Stamp.new.badge, "parent")
    sleeve = Sleeve.new
    sleeve.badge = "x"
    check("a grandparent's reader and a parent's writer", [sleeve.last_badge, sleeve.badge], ["B:x", "parent"])
    check("a defaulted parent-read attribute's storage", [m[:shade], m.attributes["shade"], m.shade, m[:tier], m.tier], ["dflt", "dflt", "parent", "base", "app"])
    check("a child's own attr_reader over the parent's reader", Pad.new.region, nil)
    check("a parent's reader reads its own constant", Card.new.badge, "parent")
    check("a parent's reader reads its own nested constant", Card.new.hue, "parent")
    check("a parent's reader asks defined? of its own constant", Card.new.tone, "parent")
    m.region = "w"
    check("a parent's own reader past a write", [m.region, m[:region]], ["parent", "w"])
    check("as_json only reads a reader once", Note.new.stamp_json, { "stamp" => "r1" })
    n = Note.new
    check("a default through an own reader", [n.handle, n[:handle], n.read_attribute(:handle), n.attributes["handle"]], ["anon", "anon", "anon", "anon"])
    check("a method named like the stored read", n.__stored_handle, "custom")
    counted = Note.new
    counted.count = "5"
    check("an integer attribute casts what it is assigned", counted.count, 5)
    written = Note.new
    written.write_attribute(:count, "7")
    written[:nick2] = "set"
    check("write_attribute and []= store an attribute", [written.count, written[:count], written.nick2, written.attributes["nick2"]], [7, 7, "set", "set"])
    check("a clone shares its attributes, a dup does not", Note.new.cloned, ["new", "new", 2, 2, 9, 2])
    check("a clone peer's numericality reads the shared raw input", Article.new.cloned_numeric, [false, false])
    check("two stored reads stepped apart", [counted.ab, counted.ab_, counted.__stored_ab], ["x", "y", "m"])
    check("a default beside an own writer is cast", [counted.score, counted[:score]], [7, 7])
    n.handle = "z"
    check("a write past the default", [n.handle, n[:handle]], ["z", "z"])
    check("a default beside an attr_writer", [n.nick2, n[:nick2], n.attributes["nick2"]], ["anon", "anon", "anon"])
  end
end
"##,
        )
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"articles\", force: :cascade do |t|\n    t.integer \"author_id\"\n    t.string \"title\"\n    t.string \"status\"\n    t.string \"byline\"\n  end\n  create_table \"memos\", force: :cascade do |t|\n    t.string \"body\"\n  end\n  create_table \"notes\", force: :cascade do |t|\n    t.string \"title\"\n  end\n  create_table \"pads\", force: :cascade do |t|\n    t.string \"body\"\n  end\n  create_table \"cards\", force: :cascade do |t|\n    t.string \"body\"\n  end\n  create_table \"stamps\", force: :cascade do |t|\n    t.string \"body\"\n  end\n  create_table \"sleeves\", force: :cascade do |t|\n    t.string \"body\"\n  end\nend\n")
}

pub const SCRIPT: &str = "AttributeApiNamesProbe.run\nputs \"probe passed\"\n";

