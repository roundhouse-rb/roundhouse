//! PostgreSQL: hstore columns, on the Ruby target against native Rails.
//!
//! The probe needs ROUNDHOUSE_PG_TEST_URL and the pg gem
//! (tests/support/pg_probe.rs), and a server that has the `hstore` extension.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/pg_probe.rs"]
mod pg_probe;

const STRUCTURE: &str = r#"CREATE EXTENSION IF NOT EXISTS hstore WITH SCHEMA public;

CREATE TABLE lamps (
    id bigserial NOT NULL,
    name character varying,
    options public.hstore,
    labels public.hstore DEFAULT ''::public.hstore NOT NULL,
    presets public.hstore DEFAULT '"dim"=>"1", "warm"=>NULL'::public.hstore,
    CONSTRAINT lamps_pkey PRIMARY KEY (id)
);
"#;

const DATABASE_YML: &str = r#"default: &default
  adapter: postgresql
  encoding: unicode

test:
  <<: *default
  database: rh_spec_hstore_columns
"#;

const APPLICATION_RECORD: &str = r#"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"#;

const LAMP: &str = r#"class Lamp < ApplicationRecord
  store_accessor :options, :color, :level

  before_save :note_color

  attr_reader :noted

  def note_color
    @noted = options_changed? ? [options_was, options] : nil
  end
end
"#;

const PROBE: &str = r##"class HstoreColumnsProbe
  def self.lines
    [new_record, assigned, texts, in_place, accessors, saved_types, dirty, queries, bulk, invalid, type, params, defaults, dumped].flatten
  end

  def self.new_record
    lamp = Lamp.new(name: "a")
    lamp.save!
    found = Lamp.find(lamp.id)
    ["new: #{Lamp.new.options.inspect} #{Lamp.new.labels.inspect} #{Lamp.new.presets.sort.inspect}",
     "found: #{found.options.inspect} #{found.labels.inspect} #{found.presets.sort.inspect}",
     "attributes: #{found.attributes["labels"].inspect} #{found[:presets]["dim"].inspect}"]
  end

  def self.assigned
    lamp = Lamp.new(options: { color: :red, level: 3, on: true, off: false, ratio: 1.5, none: nil, "blank" => "" })
    before = lamp.options.inspect
    lamp.save!
    ["assigned: #{before}", "stored: #{Lamp.find(lamp.id).options.sort.inspect}", "empty: #{Lamp.create!(options: {}).reload.options.inspect}"]
  end

  def self.texts
    values = { "quote \"q\"" => "back\\slash", "comma, " => "a=>b", "NULL" => "NULL", "řeka" => "příliš\nžluťoučký", " " => "\\\"", "'" => "o'clock" }
    lamp = Lamp.create!(options: values)
    ["texts: #{Lamp.find(lamp.id).options == values}", "sql: #{Lamp.where("options -> 'řeka' IS NOT NULL").count}"]
  end

  def self.in_place
    lamp = Lamp.create!(options: { "a" => "1", "bb" => "2" })
    lamp = Lamp.find(lamp.id)
    lamp.options["a"] = "9"
    lamp.options.delete("bb")
    changed = lamp.changed?
    lamp.save!
    reordered = Lamp.find(Lamp.create!(options: { "a" => "1", "bb" => "2" }).id)
    reordered.options = { "bb" => "2", "a" => "1" }
    ["in place: #{changed} #{Lamp.find(lamp.id).options.inspect}", "reordered: #{reordered.changed?}"]
  end

  def self.accessors
    lamp = Lamp.new
    lamp.color = "red"
    lamp.level = 5
    held = [lamp.color, lamp.level, lamp.options]
    lamp.save!
    ["accessors: #{held.inspect}", "after save: #{lamp.level.inspect} #{lamp.options.inspect}", "reloaded: #{Lamp.find(lamp.id).level.inspect}"]
  end

  def self.saved_types
    lamp = Lamp.create!(options: { "a" => "1" })
    lamp.options["on"] = false
    lamp.options[:sym] = 1
    before = lamp.options.inspect
    lamp.save!
    ["set in place: #{before}", "saved: #{lamp.options.sort.inspect} #{lamp.changed?}"]
  end

  def self.dirty
    lamp = Lamp.find(Lamp.create!(options: { "a" => "1" }).id)
    out = ["clean: #{lamp.options_changed?} #{lamp.options_was.inspect}"]
    lamp.options = { "a" => "2" }
    out << "changed: #{lamp.options_changed?} #{lamp.options_was.inspect} #{lamp.changes.inspect}"
    lamp.save!
    out << "noted: #{lamp.noted.inspect}"
    out << "previous: #{lamp.options_previously_changed?} #{lamp.options_previously_was.inspect} #{lamp.saved_change_to_options.inspect}"
    lamp.options = { a: 2 }
    out << "same: #{lamp.changed?}"
    lamp.update!(options: nil)
    out << "nil: #{Lamp.find(lamp.id).options.inspect} #{lamp.options_previously_was.inspect}"
    out
  end

  def self.queries
    Lamp.delete_all
    Lamp.create!(name: "x", options: { "color" => "red" })
    Lamp.create!(name: "y", options: { "color" => "blue", "level" => "2" })
    Lamp.create!(name: "z")
    ["arrow: #{Lamp.where("options -> 'color' = ?", "red").pluck(:name).inspect}",
     "contains: #{Lamp.where("options @> 'level => 2'::hstore").pluck(:name).inspect}",
     "nil: #{Lamp.where(options: nil).pluck(:name).inspect}",
     "text: #{Lamp.where(options: "\"color\"=>\"red\"").pluck(:name).inspect}",
     "pluck: #{Lamp.order(:name).pluck(:options).inspect}",
     "pluck two: #{Lamp.order(:name).pluck(:name, :options).inspect}"]
  end

  def self.bulk
    lamp = Lamp.find_by!(name: "x")
    lamp.update_columns(options: { level: 7 })
    out = ["update_columns: #{lamp.options.inspect} #{Lamp.find(lamp.id).options.inspect}"]
    Lamp.where(name: "y").update_all(options: { "k" => nil, level: 8 })
    out << "update_all: #{Lamp.find_by!(name: "y").options.sort.inspect}"
    Lamp.insert_all([{ name: "i", options: { "via" => "insert" } }, { name: "j", options: nil }])
    out << "insert_all: #{Lamp.where(name: %w[i j]).order(:name).pluck(:options).inspect}"
    out
  end

  def self.invalid
    lamp = Lamp.new
    lamp.options = "\"a\"=>\"1\""
    read = lamp.options.inspect
    lamp.options = "nonsense"
    raised = begin
      lamp.options.inspect
    rescue ArgumentError => e
      e.message
    end
    ["string: #{read}", "invalid: #{raised}"]
  end

  def self.type
    type = Lamp.type_for_attribute("options")
    ["type: #{type.type.inspect} #{type.serialize({ a: 1 })} #{type.deserialize("\"a\"=>NULL").inspect}"]
  end

  # What a controller hands over is an `ActionController::Parameters`, known by its `to_unsafe_h`.
  class Given
    def initialize(pairs)
      @pairs = pairs
    end

    def to_unsafe_h
      @pairs
    end
  end

  def self.params
    lamp = Lamp.create!(options: Given.new({ "color" => "red", "level" => 3 }))
    out = ["params: #{Lamp.find(lamp.id).options.inspect}"]
    Lamp.where(id: lamp.id).update_all(options: Given.new({ "color" => "blue" }))
    out << "params in update_all: #{Lamp.find(lamp.id).options.inspect}"
  end

  def self.defaults
    lamp = Lamp.create!(name: "d")
    set = Lamp.create!(name: "d", labels: { "x" => 1 })
    ["untouched: #{lamp.saved_changes.keys.inspect} #{lamp.saved_change_to_labels?} #{lamp.labels_previously_was.inspect}",
     "set: #{set.saved_changes.keys.inspect} #{set.saved_change_to_labels.inspect}"]
  end

  # As it is, loaded again from what was dumped, and with the extension in a schema the search path does not find.
  def self.dumped
    conn = ActiveRecord::Base.connection
    here = dump
    text = dump_text
    conn.execute("DROP TABLE lamps")
    conn.execute("DROP EXTENSION hstore")
    load_schema(text)
    again = dump
    conn.execute("CREATE SCHEMA extensions")
    conn.execute("ALTER EXTENSION hstore SET SCHEMA extensions")
    model = Class.new(ActiveRecord::Base) { self.table_name = "lamps" }
    made = model.create!(id: 1, options: { "k" => 1 })
    lines = here + again + dump + [model.find(made.id).options.inspect, conn.columns("lamps").map(&:type).inspect]
    lines.map { |line| "dumped: #{line}" }
  end

  def self.load_schema(text)
    tasks = Object.const_get("ActiveRecord::Tasks::DatabaseTasks")
    return tasks.load_ruby_schema(text) if tasks.respond_to?(:load_ruby_schema)
    Object.const_get("ActiveRecord::Migration").verbose = false
    File.write("schema_again.rb", text)
    load "./schema_again.rb"
  end

  def self.dump
    lines = dump_text.lines.map(&:strip)
    lines[lines.index { |line| line.start_with?("ActiveRecord::Schema") } + 1, 5] + lines.grep(/t\.hstore/)
  end

  def self.dump_text
    io = StringIO.new
    Object.const_get("ActiveRecord::SchemaDumper").dump(ActiveRecord::Base.connection_pool, io)
    io.string
  end
end
"##;

/// What native Rails requires, in order.
const LOADS: [&str; 3] = ["app/models/application_record", "app/models/lamp", "app/models/hstore_columns_probe"];

const FILES: [(&str, &str); 7] = [
    ("roundhouse.yml", ""),
    ("config/database.yml", DATABASE_YML),
    ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ("db/structure.sql", STRUCTURE),
    ("app/models/application_record.rb", APPLICATION_RECORD),
    ("app/models/lamp.rb", LAMP),
    ("app/models/hstore_columns_probe.rb", PROBE),
];

/// The model natively and emitted, same PostgreSQL.
#[test]
fn hstore_columns_match_native_rails_on_postgresql() {
    let app = FILES.iter().fold(emit_and_run::empty_app(), |app, (path, text)| app.write(path, text));
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Ruby);
    let real: Vec<_> = errors.iter().filter(|e| !e.contains("database_adapter not supported")).collect();
    assert!(real.is_empty(), "{}", errors.join("\n"));
    let Some((native, emitted_lines)) =
        pg_probe::native_and_emitted("hstore-columns", &FILES, &emitted, "rh_spec_hstore_columns", "HstoreColumnsProbe", &LOADS)
    else {
        return;
    };
    assert_eq!(native.len(), 63, "{native:#?}");
    assert_eq!(emitted_lines, native, "emitted");
}

const TEST_HELPER: &str = r#"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

module ActiveSupport
  class TestCase
    fixtures :all
  end
end
"#;

const FIXTURES: &str = r#"flat:
  name: flat
  options: { color: red, level: 3, lit: yes, none: ~ }
rendered:
  name: rendered
  options: <%= { color: "blue" }.to_json %>
nothing:
  name: nothing
  options: ~
"#;

const LAMP_TEST: &str = r##"require "test_helper"

class LampTest < ActiveSupport::TestCase
  test "fixtures" do
    assert_equal({ "color" => "red", "level" => "3", "lit" => "true", "none" => nil }, lamps(:flat).options)
    assert_equal({ "dim" => "1", "warm" => nil }, lamps(:flat).presets)
    assert_equal ["rendered"], Lamp.where("options -> 'color' = ?", "blue").pluck(:name)
    assert_nil lamps(:nothing).options
  end
end
"##;

/// Off the `search_path` the type is found by its schema; an operator (`->`) is not, in Rails either.
const LAMP_TEST_OFF_PATH: &str = r##"require "test_helper"

class LampTest < ActiveSupport::TestCase
  test "fixtures" do
    assert_equal({ "color" => "red", "level" => "3", "lit" => "true", "none" => nil }, lamps(:flat).options)
    assert_equal({ "color" => "blue" }, lamps(:rendered).options)
  end
end
"##;

/// An emitted test file runs in a schema of its own, on a database it finds empty: the schema is created there from the
/// `db/structure.sql`, whose extension goes into another schema. The second run finds the extension there.
#[test]
fn an_emitted_test_file_creates_the_hstore_columns_on_postgresql() {
    let Some(server) = pg_probe::pg_test_url::pg_test_db("hstore-columns-tests") else {
        return;
    };
    // A database of its own: the extension the app installs stays in it.
    let (base, _) = server.url.rsplit_once('/').expect("a URL naming a database");
    let sql = |statement: String| {
        let script = "require 'pg'; PG.connect(ARGV[0]).exec(ARGV[1])";
        let out = std::process::Command::new("ruby").args(["-e", script, &server.url, &statement]).output().expect("ruby");
        assert!(out.status.success(), "{statement}: {}", String::from_utf8_lossy(&out.stderr));
    };
    for schema in ["public", "extensions"] {
        let database = format!("{}_{schema}", server.schema);
        let structure = STRUCTURE.replace("public.hstore", &format!("{schema}.hstore")).replace("SCHEMA public", &format!("SCHEMA {schema}"));
        let (emitted, errors) = FILES[..6]
            .iter()
            .fold(emit_and_run::empty_app(), |app, (path, text)| app.write(path, text))
            .write("db/structure.sql", &structure)
            .write("test/test_helper.rb", TEST_HELPER)
            .write("test/fixtures/lamps.yml", FIXTURES)
            .write("test/models/lamp_test.rb", if schema == "public" { LAMP_TEST } else { LAMP_TEST_OFF_PATH })
            .emit(roundhouse::project::BuildTarget::Ruby);
        let real: Vec<_> = errors.iter().filter(|e| !e.contains("database_adapter not supported")).collect();
        assert!(real.is_empty(), "{real:#?}");
        sql(format!("CREATE DATABASE {database}"));
        let runs = ["first", "second"].map(|run| {
            let out = std::process::Command::new("ruby")
                .arg("test/models/lamp_test.rb")
                .current_dir(&*emitted)
                .env("DATABASE_URL", format!("{base}/{database}"))
                .output()
                .expect("ruby");
            let printed = format!("{schema}, {run} run:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            (out.status.success(), printed)
        });
        sql(format!("DROP DATABASE {database} WITH (FORCE)"));
        for (passed, printed) in runs {
            assert!(passed, "{printed}");
        }
    }
}
