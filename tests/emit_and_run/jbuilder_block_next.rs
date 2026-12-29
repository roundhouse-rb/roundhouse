//! #2504: `next` in a block `json` is given ends that block.

use super::jbuilder_cases::{assert_renders, Case};

const CASES: &[Case] = &[
    ("skipped", r#"json.meta do
  next unless @widget.kind
  json.a 1
end
json.tail 1
"#, r#"{"tail":1}"#),
    ("not_skipped", r#"json.meta do
  next unless @other.kind
  json.a 1
end
json.tail 1
"#, r#"{"meta":{"a":1},"tail":1}"#),
    ("after_a_pair", r#"json.meta do
  json.b 0
  next unless @widget.kind
  json.a 1
end
"#, r#"{"meta":{"b":0}}"#),
    ("key_in_element", r#"json.array!([1, 2]) do |n|
  json.meta do
    next if n == 1
    json.a n
  end
  json.n n
end
"#, r#"[{"n":1},{"meta":{"a":2},"n":2}]"#),
    ("element", r#"json.array!([1, 2, 3]) do |n|
  next if n == 2
  json.n n
end
"#, r#"[{"n":1},{"n":3}]"#),
    ("one_branch_goes_on", r#"json.k do
  if @widget.size
    json.x 1
    next if @widget.kind.nil?
    json.z 9
  end
  json.y 2
end
json.l do
  if @other.size
    json.x 1
    next if @other.kind.nil?
    json.z 9
  end
  json.y 2
end
"#, r#"{"k":{"x":1},"l":{"x":1,"z":9,"y":2}}"#),
    ("both_branches_go_on", r#"json.array!([1, 2, 3, 4]) do |n|
  if n > 1
    json.a n
    if n > 2
      next if n == 3
      json.b n
    end
    json.c n
  else
    json.d n
  end
  next if n == 4
  json.e n
end
"#, r#"[{"d":1,"e":1},{"a":2,"c":2,"e":2},{"a":3},{"a":4,"b":4,"c":4}]"#),
    ("array_after_both", r#"json.k do
  if @widget.size
    next if @widget.kind
  end
  json.array! [1, 2]
end
"#, r#"{"k":[1,2]}"#),
    ("with_a_value", r#"json.k do
  next json.none(true) if @widget.kind.nil?
  json.v 1
end
"#, r#"{"k":{"none":true}}"#),
    ("beside_a_plain_statement", r#"json.k do
  next if @widget.kind.nil?
  @widget.name
  json.v 1
end
json.t 1
"#, r#"{"t":1}"#),
    ("array_value", r#"json.k do
  next if @widget.kind.nil?
  json.array! [1, 2]
end
json.l do
  next if @other.kind.nil?
  json.array! [1, 2]
end
"#, r#"{"l":[1,2]}"#),
    ("cache_block", r#"json.a 1
json.cache! "k" do
  next if @widget.kind.nil?
  json.b 2
end
json.c 3
"#, r#"{"a":1,"c":3}"#),
    ("blank_partial", r#"json.k do
  json.partial!("widgets/meta", widget: @widget)
end
json.t 1
"#, r#"{"t":1}"#),
    ("ruby_block", r#"json.k [1, 2, 3].map { |n| next 0 if n == 2; n }
"#, r#"{"k":[1,0,3]}"#),
];

#[test]
fn next_ends_the_block_json_is_given() {
    let meta = "json.meta do\n  next unless widget.kind\n  json.a 1\nend\n";
    assert_renders(CASES, &[("widgets/_meta", meta)]);
}

#[test]
fn other_block_exits_leave_the_block() {
    assert_renders(
        &[
            ("in_begin", "json.k do\n  begin\n    json.a 1\n    next if @widget.kind.nil?\n    json.b 1\n  rescue ArgumentError\n    json.c 1\n  end\nend\n", r#"{"k":{"a":1}}"#),
            ("in_a_value", "json.k do\n  v = @widget.kind || next\n  json.v v\nend\n", r#"{}"#),
            ("in_a_case", "json.k do\n  case @widget.size\n  when 3 then next\n  end\n  json.b 1\nend\n", r#"{}"#),
            ("break_out", "json.k do\n  json.a 1\n  break if @widget.kind.nil?\n  json.b 1\nend\n", r#"{}"#),
        ],
        &[],
    );
}

/// Each `if` whose branches both go on would double the statements after it, were they written into both.
#[test]
fn repeated_exits_do_not_multiply_the_statements_after_them() {
    let template = |exits: usize| {
        let body: String = (0..exits).map(|i| format!("  if @widget.size == {i}\n    next if @widget.kind\n    json.a{i} 1\n  end\n")).collect();
        format!("json.k do\n{body}  json.last 1\nend\n")
    };
    let lines = |exits: usize| {
        let (tree, errors) = super::jbuilder_cases::app(&[("many", &template(exits))], &[]).emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.is_empty(), "{errors:#?}");
        std::fs::read_to_string(tree.join("app/views/widgets/many_json.rb")).expect("the view").lines().count()
    };
    let (four, eight) = (lines(4), lines(8));
    assert!(eight < four * 2 + 10, "{four} lines for 4, {eight} for 8");
}
