//! Fixture values of an `hstore` column, as Rails inserts them: a row's value goes through the column type's
//! `serialize` (`OID::Hstore`), which writes a Hash's keys and values by their `to_s`, a String as it is, and nil NULL.
//! What it leaves for PostgreSQL to refuse is an ingest error (unit tests in `src/ingest/fixture.rs`).

use super::emit_and_run::{Overlay, empty_app};
use roundhouse::project::BuildTarget;
use std::process::Command;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  enable_extension "hstore"

  create_table "lamps", force: :cascade do |t|
    t.string "name"
    t.hstore "options"
    t.hstore "presets", default: { "dim" => 1 }
    t.json "extra"
  end
end
"#;

const FIXTURES: &str = r#"<% shade = "dark" %>
flat:
  name: flat
  options: { color: red, level: 3, lit: true, "odd \"key\"": "a\\b", none: ~ }
nested:
  options:
    size: { w: 1, unit: cm }
    list: [1, two]
    ratio: 1.5
rendered:
  options: <%= { color: "red", level: 3, none: nil, size: { w: 1 } }.to_json %>
generated:
  options: <%= JSON.generate({ "color" => "blue" }) %>
literal:
  options: <%= '{"color":"green"}' %>
tags:
  options: { color: <%= shade %>, note: "<%= 1 + 1 %> x", none: <%= nil %> }
stored:
  options: '"color"=>"blue", "none"=>NULL'
nothing:
  options: ~
  presets: ~
  extra: { color: red }
bare:
  options:
blank:
  options: ""
empty:
  options: {}
labelled:
  options: '"$LABEL"=>"1"'
literal_tags:
  options: { a: <%= "yes" %>, b: <%= "" %>, c: "<%= "yes" %>", d: nUlL, e: "null", f: <%= :off %>, g: x<%= "yes" %>, h: '<%= '{"a":1}' %>' }
computed_tags:
  options:
    a: <%= "ye" + "s" %>
    b: <%= "" + "" %>
    c: "<%= "ye" + "s" %>"
    d: <%= "nU" + "lL" %>
    e: <%= "n" + "o" %>
    f: <%= 2 + 3 %>0
    g: <%= 1.5 + 1 %>
    h: <%= [true].first %>
    i: <%= "red, " + "blue" %>
    j: <%= "0a" + "12" %>
    k: '<%= { "a" => 1 }.to_json %>'
exact_tags:
  options: { a: <%= 1e15 %>, b: "<%= "x\u2028" + "y" %>", c: <%= "x\u2028" + "y" %>, d: <%= 1e15 * 2 %>, e: "<%= "\u2028" + "x" %>k<%= "y" + "\u2029" %>", f: "k <%= "x\u2028y" + "\u2029" %>", g: '<%= "\u2028\u2029" + "x" %> k', h: "<%= "\u2028x" + "" %><%= "y\u2028" + "z" %>" }
keys:
  options: { yes: 1, 1.50: 2.0 }
base: &base
  options: &options { a: 1, b: 2 }
other: &other
  options: { a: 3 }
merged:
  <<: *base
merged_twice:
  <<: *base
  <<: *other
merged_under:
  options:
    b: 3
    <<: *options
    c: 4
merged_over:
  options:
    <<: [*options, { a: 5, d: 6 }]
    b: 3
merged_between:
  options:
    b: 3
    <<: *options
    b: 4
true:
  options: { a: plain }
"yes":
  options: { a: quoted }
"#;

const TEST: &str = r##"require "test_helper"

class LampTest < ActiveSupport::TestCase
  test "options" do
    assert_equal({ "color" => "red", "level" => "3", "lit" => "true", "odd \"key\"" => "a\\b", "none" => nil }, lamps(:flat).options)
    assert_equal({ "size" => { "w" => 1, "unit" => "cm" }.to_s, "list" => [1, "two"].to_s, "ratio" => "1.5" }, lamps(:nested).options)
    assert_equal({ "color" => "red", "level" => "3", "none" => nil, "size" => { "w" => 1 }.to_s }, lamps(:rendered).options)
    assert_equal({ "color" => "blue" }, lamps(:generated).options)
    assert_equal({ "color" => "green" }, lamps(:literal).options)
    assert_equal({ "color" => "dark", "note" => "2 x", "none" => nil }, lamps(:tags).options)
    assert_equal({ "color" => "blue", "none" => nil }, lamps(:stored).options)
  end

  test "null is not an empty hstore" do
    assert_nil lamps(:nothing).options
    assert_nil lamps(:nothing).presets
    assert_nil lamps(:bare).options
    assert_equal({ "dim" => "1" }, lamps(:bare).presets)
    assert_equal({}, lamps(:blank).options)
    assert_equal({}, lamps(:empty).options)
    assert_equal 2, Lamp.where(options: nil).count
  end

  test "an ERB tag is read as YAML reads its text" do
    assert_equal({ "a" => "true", "b" => nil, "c" => "yes", "d" => nil, "e" => "null", "f" => "false", "g" => "xyes", "h" => "{\"a\":1}" }, lamps(:literal_tags).options)
    assert_equal({ "a" => "true", "b" => nil, "c" => "yes", "d" => nil, "e" => "false", "f" => "50", "g" => "2.5", "h" => "true", "i" => "red, blue", "j" => "0a12", "k" => "{\"a\":1}" }, lamps(:computed_tags).options)
  end

  test "an ERB tag's Float and line separator are kept" do
    assert_equal({ "a" => "1.0e+15", "b" => "x\u2028y", "c" => "x\u2028y", "d" => "2.0e+15", "e" => "\u2028xky\u2029", "f" => "k x\u2028y\u2029", "g" => "\u2028\u2029x k", "h" => "\u2028xy\u2028z" }, lamps(:exact_tags).options)
  end

  test "labels and merges" do
    assert_equal({ "labelled" => "1" }, lamps(:labelled).options)
    assert_equal({ "true" => "1", "1.5" => "2.0" }, lamps(:keys).options)
    assert_equal({ "a" => "1", "b" => "2" }, lamps(:merged).options)
    assert_equal({ "a" => "3" }, lamps(:merged_twice).options)
    assert_equal({ "b" => "2", "a" => "1", "c" => "4" }, lamps(:merged_under).options)
    assert_equal({ "a" => "1", "b" => "3", "d" => "6" }, lamps(:merged_over).options)
    assert_equal({ "b" => "4", "a" => "1" }, lamps(:merged_between).options)
    assert_equal [{ "a" => "plain" }, { "a" => "quoted" }], [lamps(:true).options, lamps(:yes).options]
  end

  test "a json column beside it keeps its JSON" do
    assert_equal({ "color" => "red" }, lamps(:nothing).extra)
  end
end
"##;

const HELPER: &str = r#"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

module ActiveSupport
  class TestCase
    fixtures :all
  end
end
"#;

fn app() -> Overlay {
    empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("test/fixtures/lamps.yml", FIXTURES)
        .write("test/models/lamp_test.rb", TEST)
        .write("test/test_helper.rb", HELPER)
}

#[test]
fn a_fixture_value_is_the_text_hstore_stores() {
    app().run_test("test/models/lamp_test.rb").assert_passes();
}

/// The bytes a decoder answers are read as UTF-8.
#[test]
fn an_erb_tags_binary_text_is_utf_8() {
    app()
        .write("test/fixtures/lamps.yml", "one:\n  options: { a: <%= [\"w6k=\"].first.unpack1(\"m\") %>, b: \"<%= [\"w6k=\"].first.unpack1(\"m\") %>\" }\n")
        .write("test/models/lamp_test.rb", "require \"test_helper\"\n\nclass LampTest < ActiveSupport::TestCase\n  test \"one\" do\n    assert_equal({ \"a\" => \"é\", \"b\" => \"é\" }, lamps(:one).options)\n  end\nend\n")
        .run_test("test/models/lamp_test.rb")
        .assert_passes();
}

/// Text whose reading the program does not know is an error, not the text.
#[test]
fn an_erb_tag_yaml_reads_as_another_value_is_an_error() {
    for (tag, text) in [("{ a: <%= '01' + '2' %> }", "012"), ("{ a: <%= 'red, ' + 'blue' %> }", "red, blue"), (r#"{ a: "<%= 'a' + '\\n' %>" }"#, r"a\\n"), (r#"{ a: <%= 'a' + "\rb" %> }"#, r"a\rb"),
        (r#"{ a: "k <%= "\u2028" + 'x' %>" }"#, r"\u2028x"), (r#"{ a: '<%= 'x' + "\u2028" %> k' }"#, r"x\u2028"), (r#"{ a: <%= "\u2028" + 'x' %> }"#, r"\u2028x")] {
        let run = empty_app()
            .write("db/schema.rb", SCHEMA)
            .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
            .write("app/models/lamp.rb", "class Lamp < ApplicationRecord\nend\n")
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write("test/fixtures/lamps.yml", &format!("one:\n  options: {tag}\n"))
            .write("test/models/lamp_test.rb", "require \"test_helper\"\n\nclass LampTest < ActiveSupport::TestCase\n  test \"one\" do\n    lamps(:one)\n  end\nend\n")
            .write("test/test_helper.rb", HELPER)
            .run_test("test/models/lamp_test.rb");
        assert!(run.errors.is_empty() && !run.program_succeeded(), "{tag}: {:?}", run.errors);
        let said = format!("writes \"{text}\", which YAML does not read as that text");
        assert!(format!("{}{}", run.stdout, run.stderr).contains(&said), "{tag}:\n{}{}", run.stdout, run.stderr);
    }
}

/// The same test, compiled as the emitted Makefile's spinel-test recipe compiles one.
#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_fixture_value_is_the_text_hstore_stores_on_spinel() {
    let (emitted, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let compiler = std::env::var("SPINEL").unwrap_or_else(|_| "spinel".into());
    let compiled = Command::new(&compiler)
        .args(["-O", "0", "--no-inline-hot", "test/lamp_test.rb", "-o", "lamp_test"])
        .current_dir(&*emitted)
        .output()
        .expect("spawn spinel");
    assert!(
        compiled.status.success(),
        "spinel test/lamp_test.rb in {}:\n{}{}",
        emitted.display(),
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
    let run = Command::new(emitted.join("lamp_test")).current_dir(&*emitted).output().expect("run");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && stdout.contains("LampTest: 6 tests passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&run.stderr)
    );
}
