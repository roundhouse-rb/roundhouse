use roundhouse::{emit::rust, runtime_src::parse_library_with_rbs};
use std::process::Command;

#[path = "support/scratch.rs"]
mod scratch;

#[test]
fn jumps_in_each_and_while_target_their_enclosing_ruby_constructs() {
    let source = br#"
module Scan
  def self.search(values)
    values.each do |value|
      next if value == 0
      return value if value > 5
      break if value < 0
    end
    0
  end
  def self.nested(rows, columns)
    rows.each do |row|
      columns.each do |column|
        return column if column > row
      end
    end
    0
  end
  def self.strict(values)
    values.each(&->(value) { return })
    7
  end
  def self.reassign(values)
    values.each do |value|
      value = 2 if value == 1
      return value
    end
    0
  end
  def self.shadow(values)
    value = 9
    values.each do |value|
      value = 2
      break
    end
    value
  end
  def self.local_jumps(values)
    begin
      values.each do |value|
        next if value == 0
        break if value < 0
      end
      values.each(&->(value) { return })
      7
    ensure
      1
    end
  end
  def self.count(n)
    i = 0
    total = 0
    while i < n
      i += 1
      next if i == 2
      break if i > 5
      total += i
    end
    total
  end
end
"#;
    let rbs = r#"
module Scan
  def self.search: (Array[Integer] values) -> Integer
  def self.nested: (Array[Integer] rows, Array[Integer] columns) -> Integer
  def self.strict: (Array[Integer] values) -> Integer
  def self.reassign: (Array[Integer] values) -> Integer
  def self.shadow: (Array[Integer] values) -> Integer
  def self.local_jumps: (Array[Integer] values) -> Integer
  def self.count: (Integer n) -> Integer
end
"#;
    let classes = parse_library_with_rbs(source, rbs, "scan.rb").unwrap();
    let mut rs = rust::emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap();
    rs.push_str(
        r#"
fn main() {
    assert_eq!(search(vec![0, 3, 7, 9]), 7);
    assert_eq!(search(vec![0, -1, 8]), 0);
    assert_eq!(nested(vec![8, 1], vec![1, 4]), 4);
    assert_eq!(nested(vec![8, 7], vec![1, 4]), 0);
    assert_eq!(strict(vec![1]), 7);
    assert_eq!(reassign(vec![1]), 2);
    assert_eq!(reassign(vec![3]), 3);
    assert_eq!(shadow(vec![1]), 9);
    assert_eq!(local_jumps(vec![0, -1]), 7);
    assert_eq!(count(4), 8);
    assert_eq!(count(9), 13);
}
"#,
    );
    let dir = scratch::dir("rust-loop-control");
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

#[test]
fn each_method_returns_cannot_cross_catch_unwind() {
    let rbs = "module Scan\n  def self.scan: (Array[Integer] values) -> Integer\nend";
    for handler in ["rescue", "ensure"] {
        for after in ["", "0"] {
            let source = format!(
                r#"
module Scan
  def self.scan(values)
    begin
      values.each {{ |value| return 7 if value == 1 }}
      3
    {handler}
      4
    end
    {after}
  end
end
"#
            );
            let classes = parse_library_with_rbs(source.as_bytes(), rbs, "scan.rb").unwrap();
            let (rs, diagnostics) = roundhouse::emit::diagnostics::scope(|| {
                rust::emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap()
            });
            assert!(
                diagnostics
                    .iter()
                    .any(|d| d.message.contains("BeginRescue not supported (rust)")),
                "{source}\n{rs}\n{diagnostics:?}"
            );
            assert!(!rs.contains("catch_unwind"), "{source}\n{rs}");
        }
    }
}

#[test]
fn narrowed_union_keeps_its_value_backed_iteration() {
    let source = br#"
module Scan
  def self.scan(values)
    if values.is_a?(Array)
      values.each { |value| next }
    end
    0
  end
end
"#;
    let rbs = "module Scan\n  def self.scan: (String | Array[Integer] values) -> Integer\nend";
    let classes = parse_library_with_rbs(source, rbs, "scan.rb").unwrap();
    let rs = rust::emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap();
    assert!(rs.contains(".as_array()"), "{rs}");
    assert!(!rs.contains(".iter().copied()"), "{rs}");
}
