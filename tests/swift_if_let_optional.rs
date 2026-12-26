#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const WIDGET: &str = r#"class Widget < ApplicationRecord
  def self.third
    n = ["a", "b"][2]
    return "none" if n.nil?
    n
  end

  def self.last_char
    m = 1
    c = "ab"[m + 6]
    if c.nil?
      "no"
    else
      c
    end
  end

  def self.gone
    ["a", "b"][5].nil?
  end

  def self.pick
    ["a", "b"][5] || "d"
  end

  def self.plain
    s = "x"
    return "none" if s.nil?
    s
  end

  def self.index_answers
    [third, last_char, gone, pick, plain]
  end
end
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key",
            "  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  add_foreign_key",
        )
        .write("app/models/widget.rb", WIDGET)
        .write("app/controllers/widgets_controller.rb", "class WidgetsController < ApplicationController\n  def indexed\n    @widgets = Widget.all\n  end\nend\n")
        .write("app/views/widgets/indexed.json.jbuilder", "json.gadget @widgets[2]\njson.newest @widgets.first\njson.oldest @widgets[-1]\n")
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"indexed\", to: \"widgets#indexed\"\n")
}

#[test]
fn cruby_answers() {
    let run = app().run_ruby("p Widget.index_answers\n");
    run.assert_passes();
    assert_eq!(run.stdout.lines().last(), Some(r#"["none", "no", true, "d", "x"]"#), "{}", run.stdout);
}

#[test]
fn a_conditional_binding_takes_an_optional() {
    let (emitted, errors) = app().emit(BuildTarget::Swift);
    assert!(errors.is_empty(), "{errors:?}");
    let read = |p: &str| std::fs::read_to_string(emitted.join("Sources/App").join(p)).unwrap();
    let view = read("app/views/Widgets.swift");
    assert!(view.contains("if let __rec0 = RhString.listAt(widgets, 2) {"), "{view}");
    assert!(view.contains("if let __rec1 = widgets.first {") && view.contains("if let __rec2 = widgets.last {"), "{view}");
    let widget = read("app/models/Widget.swift");
    for line in [
        "guard let n = RhString.listAt([\"a\", \"b\"], 2) else {",
        "if let c = RhString.at(\"ab\", m + 6) {\n            return c\n        } else {\n            return \"no\"\n        }",
        "return (RhString.listAt([\"a\", \"b\"], 5) == nil)",
        "RhString.listAt([\"a\", \"b\"], 5) as? String ?? \"d\"",
        "guard let s = (\"x\" as String?) else {",
    ] {
        assert!(widget.contains(line), "no `{line}` in:\n{widget}");
    }
    let runtime = read("runtime/RhString.swift");
    assert_eq!(runtime.matches("static func listAt<T>(").count(), 2, "{runtime}");
}
