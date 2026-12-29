//! #2503: Jbuilder serializes a value when the template ends, so a later change to it shows.

use super::jbuilder_cases::{app, assert_renders, Case};

const CASES: &[Case] = &[
    ("pair", r#"codes = ["x"]
json.codes codes
codes << "y"
"#, r#"{"codes":["x","y"]}"#),
    ("between_pairs", r#"codes = ["x"]
json.a 1 if @widget.kind
json.codes codes
json.b codes.size
codes << "y"
json.c codes.size
"#, r#"{"codes":["x","y"],"b":1,"c":2}"#),
    ("key_block", r#"codes = ["x"]
json.k do
  json.array!(codes)
  codes << "y"
end
json.t 1
"#, r#"{"k":["x","y"],"t":1}"#),
    ("two_values", r#"a = [1]
b = { x: 1 }
json.a a
json.b b
b[:y] = 2
a.push(2)
"#, r#"{"a":[1,2],"b":{"x":1,"y":2}}"#),
    ("held_in_a_literal", r#"codes = [1]
json.d({ list: codes, n: codes.size })
codes << 2
"#, r#"{"d":{"list":[1,2],"n":1}}"#),
    ("an_element", r#"rows = [{ a: 1 }]
json.rows rows
rows.first[:a] = 2
"#, r#"{"rows":[{"a":2}]}"#),
    ("another_name", r#"codes = [1]
same = codes
json.codes codes
same << 2
"#, r#"{"codes":[1,2]}"#),
    ("string", r#"s = +"a"
json.s s
s << "b"
"#, r#"{"s":"ab"}"#),
    ("record", r#"json.g @gadget
@gadget.name = "zz"
"#, r#"{"g":{"id":1,"name":"zz","widget_id":1,"made_at":"2026-12-07T10:01:10.123Z"}}"#),
    ("reassigned", r#"codes = [1]
json.a codes
codes << 2
codes = [3]
json.b codes
"#, r#"{"a":[1,2],"b":[3]}"#),
    ("in_a_later_value", r#"codes = [1, 2]
json.a codes
json.b codes.pop
"#, r#"{"a":[1],"b":2}"#),
    ("own_in_each_round", r#"json.rows([1, 2]) do |n|
  codes = [n]
  json.codes codes
  codes << 9
end
"#, r#"{"rows":[{"codes":[1,9]},{"codes":[2,9]}]}"#),
    ("taken_in_each_round", r#"codes = ["x", "y"]
json.rows([1, 2]) do |n|
  c = codes.shift
  json.c c
end
"#, r#"{"rows":[{"c":"x"},{"c":"y"}]}"#),
    ("shifted_integer", r#"n = 1
json.k do
  json.n n
end
json.shifted n << 2
"#, r#"{"k":{"n":1},"shifted":4}"#),
    ("integer_beside_a_parameter", r#"n = 1
n += 1
json.k do
  json.n n
end
json.rows([5]) do |n|
  json.n n
end
json.shifted n << 2
"#, r#"{"k":{"n":2},"rows":[{"n":5}],"shifted":8}"#),
    ("shadowed_integer", r#"n = 1
json.rows([[1]]) do |n|
  json.n n
  n << 2
end
json.n n
"#, r#"{"rows":[{"n":[1,2]}],"n":1}"#),
    ("part_of_a_string", r#"s = +"ab"
json.k do
  json.s s
end
s[0].upcase!
"#, r#"{"k":{"s":"ab"}}"#),
    ("after_a_next", r#"codes = [0]
json.k do
  next if @widget.size
  json.codes codes
  codes << 1
end
json.t 1
"#, r#"{"t":1}"#),
];

#[test]
fn a_value_changed_later_renders_as_it_ends() {
    assert_renders(CASES, &[]);
}

/// A statement that never reaches `json` still runs.
#[test]
fn a_statement_beside_the_json_calls_runs() {
    assert_renders(
        &[
            ("before_the_call", "codes = [\"x\"]\ncodes << \"y\"\njson.codes codes\n", r#"{"codes":["x","y"]}"#),
            ("counted", "n = 0\nn += 1\njson.n n\n", r#"{"n":1}"#),
            ("counted_in_a_block", "n = 0\njson.rows([5, 6]) do |v|\n  n += v\n  json.n n\nend\njson.total n\n", r#"{"rows":[{"n":5},{"n":11}],"total":11}"#),
            ("looped", "n = 0\n[1, 2].each { |v| n += v }\njson.n n\n", r#"{"n":3}"#),
            ("under_a_condition", "codes = []\nif @widget.size\n  codes << 1\nend\njson.codes codes\n", r#"{"codes":[1]}"#),
            ("on_a_record", "@widget.name = \"zz\"\njson.name @widget.name\n", r#"{"name":"zz"}"#),
            ("in_a_partial", "json.partial!(\"widgets/counted\", n: 1)\n", r#"{"n":2}"#),
        ],
        &[("widgets/_counted", "n += 1\njson.n n\n")],
    );
}

#[test]
fn a_value_changed_from_outside_its_block_is_the_changed_one() {
    assert_renders(
        &[
            ("after_the_block", "codes = [1]\njson.k do\n  json.codes codes\nend\ncodes << 2\n", r#"{"k":{"codes":[1,2]}}"#),
            ("after_the_condition", "codes = [1]\njson.codes codes if @widget.size\ncodes << 2\n", r#"{"codes":[1,2]}"#),
            ("in_another_round", "codes = [0]\njson.rows([1, 2]) do |n|\n  json.codes codes\n  codes << n\nend\n", r#"{"rows":[{"codes":[0,1,2]},{"codes":[0,1,2]}]}"#),
            ("under_a_rescue", "codes = [0]\nbegin\n  json.codes codes\n  codes << 1\nrescue ArgumentError\n  json.b 1\nend\n", r#"{"codes":[0,1]}"#),
        ],
        &[],
    );
}

#[test]
fn a_value_not_changed_later_is_written_where_its_call_stands() {
    let template = "codes = [\"x\"]\njson.codes codes\nmore = codes + [\"y\"]\njson.more more\n";
    let (tree, errors) = app(&[("plain", template)], &[]).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let view = std::fs::read_to_string(tree.join("app/views/widgets/plain_json.rb")).expect("the view");
    let written = view.replace(".freeze", "");
    let body: Vec<&str> = written.lines().map(str::trim).filter(|l| !l.starts_with('#')).collect();
    assert_eq!(
        body,
        [
            "module Views",
            "module Widgets",
            "def self.plain_json",
            "io = String.new",
            "io << \"{\"",
            "codes = [\"x\"]",
            "io << \"\\\"codes\\\":\"",
            "io << JsonBuilder.encode_value(codes)",
            "more = codes + [\"y\"]",
            "io << \",\"",
            "io << \"\\\"more\\\":\"",
            "io << JsonBuilder.encode_value(more)",
            "io << \"}\"",
            "io",
            "end",
            "end",
            "end",
        ],
        "{view}"
    );
}
