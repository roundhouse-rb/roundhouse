//! A `where` on a `serialize … coder:` column compares what the coder dumps the value to, as Rails' serialized type
//! casts it for the database: a scalar is the dumped text (nil is `IS NULL`), an Array of several an `IN` list of each
//! dumped, and a one-element Array that element's predicate; for a value in a local and a literal in a model method,
//! with `where.not`, `find_by` and `exists?`. The expected values are Rails 8.1.4's.
//!
//! Shared by `emit_and_run` (ruby) and `serialize_coder_where_spinel` (the Spinel lane).

use super::emit_and_run;

pub const SCHEMA: &str = "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"tasks\", force: :cascade do |t|\n    t.text \"arguments\"\n    t.string \"name\"\n  end\nend\n";

pub const ARGS: &str = "class Args\n  def self.load(data)\n    data.nil? ? [] : JSON.parse(data)\n  end\n\n  def self.dump(value)\n    JSON.generate(value)\n  end\nend\n";

pub const SCRIPT: &str = r#"Task.create!(name: "a", arguments: [1, "x"])
Task.create!(name: "b", arguments: [])
Task.create!(name: "c", arguments: ["q"])
Task.create!(name: "d", arguments: "q")
got = []
want_ax = [[1, "x"], ["q"]]
got << Task.where(arguments: want_ax).order(:name).pluck(:name)
one = [1, "x"]
got << Task.where(arguments: one).order(:name).pluck(:name)
empty = []
got << Task.where(arguments: empty).order(:name).pluck(:name)
none = nil
got << Task.where(arguments: none).order(:name).pluck(:name)
q = "q"
got << Task.where(arguments: q).order(:name).pluck(:name)
got << Task.where(arguments: "q").order(:name).pluck(:name)
got << Task.where.not(arguments: [["q"]]).order(:name).pluck(:name)
got << Task.find_by(arguments: q)&.name
got << Task.exists?(arguments: "q")
got << Task.named_q&.name
got << Task.where("tasks.arguments" => "q").pluck(:name)
got << Task.where(tasks: { arguments: "q" }).pluck(:name)
lo = "a"
hi = "z"
begin
  Task.where(arguments: lo..hi).to_a
  got << :no_raise
rescue NotImplementedError
  got << :range_refused
end
both = [nil, "q"]
got << Task.where(arguments: both).order(:name).pluck(:name)
[[nil, ["q"]], [[], []], [nil, [], []]].each do |v|
  got << Task.where(arguments: v).order(:name).pluck(:name)
  got << Task.where.not(arguments: v).order(:name).pluck(:name)
end
rel = Task.order(:name)
rel.to_a.first.name = "edited"
begin
  rel.find_by(arguments: lo..hi)
rescue NotImplementedError
end
got << rel.to_a.first.name
Task.create!(name: "e", arguments: 1)
ra = Task.find_by(name: "a")
got << Task.where(arguments: ra).order(:name).pluck(:name)
got << Task.where(arguments: [ra, nil]).order(:name).pluck(:name)
got << Task.where(arguments: [ra, "q"]).order(:name).pluck(:name)
"#;

pub const WANT: &str = r#"[["a", "c"], [], [], ["b"], ["d"], ["d"], ["a", "c"], "d", true, "d", ["d"], ["d"], :range_refused, ["b", "d"], ["b", "d"], ["a", "c"], [], [], ["b"], [], "edited", ["e"], ["b", "e"], ["d", "e"]]"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/args.rb", ARGS)
        .write("app/models/task.rb", "class Task < ApplicationRecord\n  serialize :arguments, coder: Args\n\n  def self.named_q\n    find_by(arguments: \"q\")\n  end\nend\n")

}

pub fn script() -> String {
    format!("{SCRIPT}raise \"got: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"coded where passed\"\n")
}
