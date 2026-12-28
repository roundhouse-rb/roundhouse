use roundhouse::emit::rust::emit_runtime_module;
use roundhouse::runtime_src::parse_library_with_rbs;
use std::process::Command;

#[path = "support/scratch.rs"]
mod scratch;

#[test]
fn counted_first_and_last_copy_the_selected_slice() {
    let source = br#"
class Windows
  def self.prefix(items, n)
    items.first(n)
  end
  def self.suffix(items, n)
    items.last(n)
  end
  def self.take_n(items, n)
    items.take(n)
  end
  def self.drop_n(items, n)
    items.drop(n)
  end
  def self.append_then_last(items)
    items.last(begin; items << 4; 1; end)
  end
  def self.both(items)
    [items.first(1), items.last(1)]
  end
end
"#;
    let rbs = r#"
class Windows
  def self.prefix: (Array[Integer] items, Integer n) -> Array[Integer]
  def self.suffix: (Array[Integer] items, Integer n) -> Array[Integer]
  def self.take_n: (Array[Integer] items, Integer n) -> Array[Integer]
  def self.drop_n: (Array[Integer] items, Integer n) -> Array[Integer]
  def self.append_then_last: (Array[Integer] items) -> Array[Integer]
  def self.both: (Array[String] items) -> Array[Array[String]]
end
"#;
    let classes = parse_library_with_rbs(source, rbs, "array_windows.rb").unwrap();
    let mut rs = emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap();
    rs.push_str(
        r#"
mod errors_ext;
fn main() {
    assert_eq!(append_then_last(vec![1, 2, 3]), [4]);
    assert_eq!(prefix(vec![1, 2, 3], 2), [1, 2]);
    assert_eq!(suffix(vec![1, 2, 3], 2), [2, 3]);
    assert_eq!(both(vec!["one".into(), "two".into()]), [["one"], ["two"]]);
    assert_eq!(take_n(vec![1, 2, 3], 2), [1, 2]);
    assert_eq!(drop_n(vec![1, 2, 3], 2), [3]);
    for take in [prefix, suffix] {
        assert!(take(vec![1], 0).is_empty());
        assert!(take(vec![], 1).is_empty());
        assert_eq!(take(vec![1], i64::MAX), [1]);
    }
    std::panic::set_hook(Box::new(|_| {}));
    for (run, message) in [
        (prefix as fn(Vec<i64>, i64) -> Vec<i64>, "negative array size"),
        (suffix, "negative array size"),
        (take_n, "attempt to take negative size"),
        (drop_n, "attempt to drop negative size"),
    ] {
        let error = std::panic::catch_unwind(|| run(vec![1], -1)).unwrap_err();
        let raised = errors_ext::Rescued::from_panic(error.as_ref());
        assert_eq!(raised.class, "ArgumentError");
        assert_eq!(raised.message, message);
    }
}
"#,
    );
    let dir = scratch::dir("rust-array_windows");
    std::fs::write(
        dir.join("errors_ext.rs"),
        include_str!("../runtime/rust/errors_ext.rs"),
    )
    .unwrap();
    std::fs::write(dir.join("main.rs"), &rs).unwrap();
    let result = Command::new("rustc")
        .current_dir(&dir)
        .args(["--edition=2024", "main.rs", "-o", "probe"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{rs}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(Command::new(dir.join("probe")).status().unwrap().success());
}
