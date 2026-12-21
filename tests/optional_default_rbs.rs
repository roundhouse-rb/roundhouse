//! An optional parameter's declared type covers its own default. view_component's `render(options = {}, args = {})`
//! was typed from its calls alone (`?Ui::Button options`), and Spinel refused the `{}` default in that slot.
use std::path::PathBuf;

fn rbs(source: &str) -> String {
    let tree = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/services/renderer.rb", source),
    ].into_iter().map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec())).collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).unwrap();
    roundhouse::session::analyze_and_lower(&mut app);
    roundhouse::emit::ruby::emit_library(&app).into_iter()
        .filter(|f| f.path.extension().is_some_and(|e| e == "rbs"))
        .map(|f| f.content).collect::<Vec<_>>().join("\n")
}

#[test]
fn a_hash_default_widens_a_parameter_typed_from_its_calls() {
    let rbs = rbs("class Button\nend\n\nclass Renderer\n  def render(options = {}, args = {})\n    options\n    nil\n  end\n\n  def go\n    render(Button.new)\n  end\nend\n");
    assert!(!rbs.contains("?Button options"), "{rbs}");
    assert!(rbs.contains("?untyped options"), "{rbs}");
}

#[test]
fn a_nil_default_keeps_the_declared_type() {
    let rbs = rbs("class Renderer\n  def label(text = nil)\n    text.to_s\n  end\n\n  def go\n    label(\"x\")\n  end\nend\n");
    assert!(!rbs.contains("?untyped text"), "{rbs}");
}

/// A type no wider than its literal default says what the default is, not what callers pass: view_component's
/// `icon(key, size: "md")` declared `?size: String`, and `icon(…, size: :sm)` handed Spinel a Symbol in that slot.
#[test]
fn a_type_taken_from_its_literal_default_alone_is_left_untyped() {
    let rbs = rbs("class Renderer\n  def self.icon(key, size: \"md\")\n    size.to_s\n  end\nend\n");
    assert!(rbs.contains("?size: untyped") || rbs.contains("?untyped size"), "{rbs}");
    assert!(!rbs.contains("String size") && !rbs.contains("size: String"), "{rbs}");
}

/// A method answering such a parameter answers whatever the caller passed, so its return is untyped too.
#[test]
fn a_method_answering_a_default_typed_parameter_returns_untyped() {
    let rbs = rbs("class Renderer\n  def self.echo(size: \"md\")\n    size\n  end\nend\n");
    assert!(rbs.contains("-> untyped"), "{rbs}");
    assert!(!rbs.contains("-> String"), "{rbs}");
}

/// A tail assignment answers what it assigns.
#[test]
fn a_tail_assignment_of_a_default_typed_parameter_returns_untyped() {
    let rbs = rbs("class Renderer\n  def self.echo(size: \"md\")\n    copy = size\n  end\nend\n");
    assert!(!rbs.contains("-> String"), "{rbs}");
}
