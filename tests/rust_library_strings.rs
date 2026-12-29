use roundhouse::emit::rust::emit_runtime_module;
use roundhouse::runtime_src::parse_library_with_rbs;
use std::process::Command;

#[path = "support/scratch.rs"]
mod scratch;

#[test]
fn string_search_offsets_and_split_limits() {
    let source = br#"
class Pieces
  def self.locate(text, needle, offset)
    text.index(needle, offset)
  end
  def self.before(text, needle, offset)
    text.rindex(needle, offset)
  end
  def self.shadow(text, __s, __p)
    text.index(__s, __p)
  end
  def self.last_dot(text)
    text.rindex(".")
  end
  def self.fields(text, limit)
    text.split(".", limit)
  end
  def self.field(text, i)
    text.split(".")[i].to_s
  end
  def self.local_field(text)
    parts = text.split(".")
    parts[0].to_s
  end
  def self.raw_field(text)
    text.split(".")[0]
  end
  def self.first_field(text)
    text.split(".")[0].to_s.strip
  end
  def self.words(text)
    text.split(".")
  end
end
"#;
    let rbs = r#"
class Pieces
  def self.locate: (String text, String needle, Integer offset) -> Integer?
  def self.before: (String text, String needle, Integer offset) -> Integer?
  def self.shadow: (String text, String __s, Integer __p) -> Integer?
  def self.last_dot: (String text) -> Integer?
  def self.fields: (String text, Integer limit) -> Array[String]
  def self.field: (String text, Integer i) -> String
  def self.local_field: (String text) -> String
  def self.raw_field: (String text) -> String
  def self.first_field: (String text) -> String
  def self.words: (String text) -> Array[String]
end
"#;
    let classes = parse_library_with_rbs(source, rbs, "strings.rb").unwrap();
    let mut rs = emit_runtime_module(&classes[0].methods().cloned().collect::<Vec<_>>()).unwrap();
    rs.push_str(
        r#"
fn main() {
    assert_eq!(first_field(" a .b"), "a");
    assert_eq!(first_field(""), "");
    assert_eq!(first_field("."), "");
    assert_eq!(local_field("."), "");
    assert_eq!(local_field(""), "");
    assert_eq!(local_field("abc.def"), "abc");
    assert_eq!(field("a.b.", -1), "b");
    assert_eq!(field("a.b.", 2), "");
    assert_eq!(raw_field("a.b."), "a");
    assert_eq!(shadow("a.b.", ".", 2), Some(3));
    assert_eq!(locate("💡.ô.", ".", -2), Some(3));
    assert_eq!(locate(".", ".", -2), None);
    assert_eq!(locate("💡", "", 1), Some(1));
    assert_eq!(locate("💡", "", 2), None);
    assert_eq!(last_dot("💡.ô."), Some(3));
    assert_eq!(before("💡.ô.", ".", -2), Some(1));
    assert_eq!(before("💡.ô.", "ô.", 2), Some(2));
    assert_eq!(before("💡.ô.", "ô.", 1), None);
    assert_eq!(before("💡.ô.", "", 99), Some(4));
    assert_eq!(before("💡", "", -2), None);
    assert_eq!(fields("a.b.c", 2), ["a", "b.c"]);
    assert_eq!(fields("a..", -1), ["a", "", ""]);
    assert_eq!(fields("a..", 0), ["a"]);
    assert_eq!(words("a.."), ["a"]);
    assert!(fields("", -1).is_empty());
}
"#,
    );
    let dir = scratch::dir("rust-strings");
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
