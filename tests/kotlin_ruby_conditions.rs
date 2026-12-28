use roundhouse::emit::kotlin;
use roundhouse::runtime_src::parse_library_with_rbs;
use std::process::Command;

#[path = "support/scratch.rs"]
mod scratch;

fn generated() -> String {
    let classes = parse_library_with_rbs(
        br#"
class Marker
  def initialize(value)
    @value = value
  end
  def select(flag)
    value = 9
    if flag
      @value
    else
      value
    end
  end
  def compound(flag, other)
    if !flag || (flag && other)
      1
    else
      0
    end
  end
end
module Store
  def self.read
    @slots = 7
    slots = 9
    @slots
  end
end
"#,
        r#"
class Marker
  @value: Integer
  def initialize: (Integer value) -> void
  def select: (untyped flag) -> Integer
  def compound: (untyped flag, untyped other) -> Integer
end
module Store
  def self.read: () -> Integer
end
"#,
        "marker.rb",
    )
    .unwrap();
    classes
        .iter()
        .map(|c| kotlin::emit_library_class_result(c).unwrap())
        .collect()
}

#[test]
fn dynamic_argument_uses_ruby_truth_and_local_does_not_hide_field() {
    let code = generated();
    let select = code
        .split_once("fun select(")
        .unwrap()
        .1
        .split("fun compound(")
        .next()
        .unwrap();
    assert!(
        select.contains("flag != null && (flag as? Boolean) != false"),
        "{code}"
    );
    assert!(select.contains("this.value"), "{code}");
    assert!(code.contains("this.slots.get()"), "{code}");
}

#[test]
#[ignore = "requires kotlinc and java"]
fn kotlin_conditions_run() {
    let dir = scratch::dir("kotlin-conditions");
    let mut code = generated();
    code.push_str(
        r#"
fun main() {
    val marker = Marker(7L)
    check(marker.select(null) == 9L)
    check(marker.select(false) == 9L)
    check(marker.select(true) == 7L)
    check(marker.select(0L) == 7L)
    check(marker.select("") == 7L)
    val tricky = object {
        override fun equals(other: Any?) = error("truthiness must not call equals")
    }
    check(marker.select(tricky) == 7L)
    check(marker.compound(false, null) == 1L)
    check(marker.compound(0L, false) == 0L)
    check(marker.compound("", tricky) == 1L)
    check(Store.read() == 7L)
}
"#,
    );
    std::fs::write(dir.join("Main.kt"), &code).unwrap();
    for (tool, args) in [
        (
            "kotlinc",
            &["Main.kt", "-include-runtime", "-d", "probe.jar"][..],
        ),
        ("java", &["-jar", "probe.jar"][..]),
    ] {
        let out = Command::new(tool)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{code}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
