use roundhouse::{analyze::mutates_self, runtime_src::parse_library_with_rbs};

#[test]
fn captured_writes_and_nested_calls_reach_the_enclosing_method() {
    let source = br##"
class Counter
  def initialize
    @count = 0
  end
  def bump
    @count += 1
    @count
  end
  def record
    snapshot = (@count = 1)
    snapshot
  end
  def bump_all(values)
    values.each { |value| bump }
    @count
  end
  def reset_all(values)
    values.each { |value| @count = value }
    @count
  end
  def label
    "#{self.bump}"
  end
  def nested
    [label]
  end
  def read(other)
    [@count, other.bump]
  end
end
"##;
    let rbs = r#"
class Counter
  @count: Integer
  def initialize: () -> void
  def bump: () -> Integer
  def record: () -> Integer
  def bump_all: (Array[Integer] values) -> Integer
  def reset_all: (Array[Integer] values) -> Integer
  def label: () -> String
  def nested: () -> Array[String]
  def read: (Counter other) -> Array[Integer]
end
"#;
    let classes = parse_library_with_rbs(source, rbs, "counter.rb").unwrap();
    let writes = mutates_self::self_mutating(classes[0].methods());
    for method in ["bump", "record", "bump_all", "reset_all", "label", "nested"] {
        assert!(writes.contains(method), "missed {method} in {writes:?}");
    }
    assert!(!writes.contains("read"), "{writes:?}");
}
