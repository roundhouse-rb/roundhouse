//! Templates whose JSON cannot be written from top to bottom, and the shapes that can beside them. The answers are
//! jbuilder 2.15.1's under Rails 8.1.4; most are its own tests (`jbuilder_test.rb`, `jbuilder_template_test.rb`).

use super::emit_and_run;

/// name, template, body
pub const TEMPLATES: &[(&str, &str, &str)] = &[
    ("additive", "json.author do\n  json.name \"David\"\nend\njson.author do\n  json.age 32\nend\n", r#"{"author":{"name":"David","age":32}}"#),
    ("again", "json.a 1\njson.b 2\njson.a 3\n", r#"{"a":3,"b":2}"#),
    ("children", "json.comments do\n  json.child! { json.content \"hello\" }\n  json.child! { json.content \"world\" }\nend\n", r#"{"comments":[{"content":"hello"},{"content":"world"}]}"#),
    ("camel", "json.key_format! camelize: :lower\njson.camel_style do\n  json.sub_key 1\nend\n", r#"{"camelStyle":{"subKey":1}}"#),
    ("steps", "json.key_format! :singularize, :dasherize, :upcase\njson.big_pills 1\n", r#"{"BIG-PILL":1}"#),
    ("scoped", "json.set! :level2 do\n  json.key_format! :upcase\n  json.value \"two\"\nend\njson.level1 \"one\"\n", r#"{"level2":{"VALUE":"two"},"level1":"one"}"#),
    ("by_proc", "json.key_format! ->(key) { key + \"!\" }\njson.oats \"foo\"\n", r#"{"oats!":"foo"}"#),
    ("deep", "json.key_format! :upcase\njson.deep_format_keys!\njson.names [{ first: 1, last: [{ a: 2 }] }]\n", r#"{"NAMES":[{"FIRST":1,"LAST":[{"A":2}]}]}"#),
    ("shallow", "json.key_format! :upcase\njson.names [{ first: 1 }]\n", r#"{"NAMES":[{"first":1}]}"#),
    ("no_nils", "json.ignore_nil!\njson.name \"Bob\"\njson.dne nil\n", r#"{"name":"Bob"}"#),
    ("null", "json.author do\n  json.null!\nend\njson.b 1\n", r#"{"author":null,"b":1}"#),
    ("extracted", "json.comments @comments, :content, :id\njson.first @comments.first, :content\n", r#"{"comments":[{"content":"hello","id":1},{"content":"world","id":2}],"first":{"content":"hello"}}"#),
    ("from_hash", "person = { name: \"Jim\", age: 34 }\njson.extract! person, :name, :age\n", r#"{"name":"Jim","age":34}"#),
    ("nested", "nested = Jbuilder.new { |json| json.nested_value \"Test\" }\njson.value \"Top\"\njson.nested nested\n", r#"{"value":"Top","nested":{"nested_value":"Test"}}"#),
    ("added", "json.array! [1]\njson.array! [2, 3]\n", "[1,2,3]"),
    ("called", "json.(@comments) do |comment|\n  json.content comment.content\nend\n", r#"[{"content":"hello"},{"content":"world"}]"#),
    ("wrapped", "json.comments @wrapped do |comment|\n  json.id comment.id\nend\n", r#"{"comments":[{"id":1},{"id":2}]}"#),
    ("with_local", "json.comments @comments, partial: \"comment\", as: :comment, loud: true\njson.one @comments.first, partial: \"comment\", as: :comment\n", r#"{"comments":[{"content":"hello","loud":true},{"content":"world","loud":true}],"one":{"content":"hello","loud":null}}"#),
    ("around_partial", "json.a { json.x 1 }\njson.partial! \"tail\"\njson.a { json.z 3 }\n", r#"{"a":{"x":1,"y":2,"z":3},"tail":true}"#),
    ("string_keys", "json.extract!({ \"name\" => \"a\" }, \"name\")\n", r#"{"name":"a"}"#),
    ("outer_name", "comment = \"outer\"\njson.array! @comments, partial: \"comment\", as: :comment, loud: comment\n", r#"[{"content":"hello","loud":"outer"},{"content":"world","loud":"outer"}]"#),
    ("answered", "json.ignore_nil!\nvalue = json.a(1)\njson.b value\n", r#"{"a":1,"b":1}"#),
    ("once_a_key", "i = 0\njson.key_format!(->(key) { i += 1; key + i.to_s })\njson.a 1\njson.a 2\n", r#"{"a1":2}"#),
    ("either", "one = @comments.size == 2\njson.a 1 if one\njson.a 2 unless one\n", r#"{"a":1}"#),
    ("cached_built", "json.ignore_nil!\njson.cache_if! true, \"key\", expires_in: @comments.size do\n  json.a 1\nend\n", r#"{"a":1}"#),
    ("twice_named", "json.extract!({ a: 1, b: 2 }, :a, :a, :b)\n", r#"{"a":1,"b":2}"#),
    ("in_order", "json.one @comments.shift, partial: \"comment\", as: :comment, loud: @comments.shift.content\n", r#"{"one":{"content":"hello","loud":"world"}}"#),
    ("shared_list", "json.array! @comments, partial: \"seen\", as: :comment, seen: []\n", r#"[{"seen":1},{"seen":2}]"#),
    ("cached", "json.cache_if! @comments.size > 1, \"key\", expires_in: 60 do\n  json.a 1\nend\njson.b 2\n", r#"{"a":1,"b":2}"#),
    ("time", "json.at Time.utc(2018, 5, 13, 11, 51, 0)\n", r#"{"at":"2018-05-13T11:51:00.000Z"}"#),
];

pub fn app() -> emit_and_run::Overlay {
    let mut actions = String::new();
    let mut routes = String::new();
    let mut app = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/models/note.rb", "class Note\n  attr_reader :content, :id\n\n  def initialize(content, id)\n    @content = content\n    @id = id\n  end\nend\n")
        .write("app/models/wrapped.rb", "class Wrapped\n  def initialize(items)\n    @items = items\n  end\n\n  delegate :map, :count, to: :@items\nend\n")
        .write("app/views/trees/_comment.json.jbuilder", "json.content comment.content\njson.loud local_assigns[:loud]\n")
        .write("app/views/trees/_tail.json.jbuilder", "json.a { json.y 2 }\njson.tail true\n")
        .write("app/views/trees/_seen.json.jbuilder", "seen << comment.id\njson.seen seen.size\n");
    for (name, template, _) in TEMPLATES {
        actions.push_str(&format!("\n  def {name}\n  end\n"));
        routes.push_str(&format!("  get \"/{name}\", to: \"trees#{name}\", defaults: {{ format: :json }}\n"));
        app = app.write(&format!("app/views/trees/{name}.json.jbuilder"), template);
    }
    app.write(
        "app/controllers/trees_controller.rb",
        &format!("class TreesController < ApplicationController\n  before_action do\n    @comments = [Note.new(\"hello\", 1), Note.new(\"world\", 2)]\n    @wrapped = Wrapped.new(@comments)\n  end\n{actions}end\n"),
    )
    .write("config/routes.rb", &format!("Rails.application.routes.draw do\n{routes}end\n"))
}
