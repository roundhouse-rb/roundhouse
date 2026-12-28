use roundhouse::{emit::rust, runtime_src::parse_library_with_rbs};
use std::process::Command;

#[path = "support/scratch.rs"]
mod scratch;

#[test]
fn signed_blocks_keep_their_return_type_across_repeated_calls() {
    let source = br#"
module Rows
  def self.transformed(values)
    values.map { |value| yield(value) }
  end

  def self.twice(value)
    first = yield(value)
    yield(first)
  end

  def self.once
    yield
  end

  def self.wrapped
    once { yield }
  end

  def self.choose(flag)
    if flag
      yield
    else
      yield
    end
  end
end
"#;
    let rbs = r#"
module Rows
  def self.transformed: (Array[Integer] values) { (Integer) -> Integer } -> Array[Integer]
  def self.twice: (Integer value) { (Integer) -> Integer } -> Integer
  def self.once: () { () -> String } -> String
  def self.wrapped: () { () -> String } -> String
  def self.choose: (bool flag) { () -> String } -> String
end
"#;
    let classes = parse_library_with_rbs(source, rbs, "rows.rb").unwrap();
    let mut rs = rust::emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap();
    rs.push_str(
        r#"
fn main() {
    let mut calls = 0;
    let rows = transformed(vec![2, 4], |value| {
        calls += 1;
        value + calls
    });
    assert_eq!(rows, [3, 6]);
    assert_eq!(calls, 2);
    assert_eq!(twice(10, |value| value + 1), 12);
    let text = String::from("moved");
    assert_eq!(once(move || text), "moved");
    let text = String::from("wrapped");
    assert_eq!(wrapped(move || text), "wrapped");
    for flag in [true, false] {
        let text = String::from("chosen");
        assert_eq!(choose(flag, move || text), "chosen");
    }
}
"#,
    );
    let dir = scratch::dir("rust-repeated-yield");
    std::fs::write(dir.join("main.rs"), &rs).unwrap();
    let output = Command::new("rustc")
        .current_dir(&dir)
        .args(["--edition=2024", "main.rs", "-o", "probe"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{rs}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(Command::new(dir.join("probe")).status().unwrap().success());
}
