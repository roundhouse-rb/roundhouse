//! The Ruby lane of `support/untyped_argument_app.rs` (#1652), and the sidecar Spinel is given.

use roundhouse::project::BuildTarget;

use super::emit_and_run;
use super::untyped_argument_app::{SCRIPT, app};

fn assert_lines(app: emit_and_run::Overlay, sidecar: &str, lines: &[&str]) {
    let (tree, _errors) = app.emit(BuildTarget::Spinel);
    let text = std::fs::read_to_string(tree.join(sidecar)).expect(sidecar);
    for line in lines {
        assert!(text.contains(line), "{line}: {text}");
    }
}

#[test]
fn a_keyword_an_untyped_caller_reaches_ships_untyped() {
    assert_lines(
        app(),
        "app/models/slot_probe.rbs",
        &[
            "def self.named: (value: untyped)",
            "def self.defaulted: (String first, ?value: untyped)",
            "def self.gathered: (String first, **untyped rest)",
            "def self.listed: (Array[untyped] values)",
            "def self.sent: (value: untyped)",
            "def self.relay: (value: untyped)",
            "def self.reached: (value: untyped)",
            "def self.yielded: (value: untyped)",
            "attr_reader name: untyped",
            // Every caller types these.
            "def self.always: (value: String)",
            "def self.always_listed: (Array[String] values)",
            "def self.maybe: (value: String?)",
        ],
    );
}

#[test]
fn an_override_is_widened_by_its_own_callers_alone() {
    assert_lines(app(), "app/models/child_label.rbs", &["def label: (value: untyped)"]);
    assert_lines(app(), "app/models/base_label.rbs", &["def label: (value: String)"]);
}

#[test]
fn a_super_widens_the_method_above() {
    assert_lines(app(), "app/models/up_probe.rbs", &["def given: (untyped value)", "def bare: (value: untyped)", "def kept: (String value)", "attr_reader name: untyped"]);
}

#[test]
fn a_view_passing_an_untyped_value_widens_the_helper() {
    let app = emit_and_run::real_blog()
        .write("app/helpers/badge_helper.rb", "module BadgeHelper\n  def badge(value) = value.to_s\n  def plain(value) = value.to_s\nend\n")
        .edit(
            "app/views/articles/index.html.erb",
            "<h1 class=\"font-bold text-4xl\">Articles</h1>",
            "<%= badge(\"x\") %><%= plain(\"x\") %><% JSON.parse('{\"a\": 1}').each do |k, v| %><%= badge(v) %><% end %>",
        );
    assert_lines(app, "app/models/badge_helper.rbs", &["def self.badge: (untyped value)", "def self.plain: (String value)"]);
}

#[test]
fn an_authors_declaration_stays() {
    let app = emit_and_run::real_blog()
        .write("sig/declared_probe.rbs", "class DeclaredProbe\n  def self.named: (value: String) -> String\nend\n")
        .write(
            "app/models/declared_probe.rb",
            "class DeclaredProbe\n  def self.named(value:) = value.to_s\n  def self.untyped(json) = [named(value: \"a\"), named(value: json[\"n\"])]\nend\n",
        );
    assert_lines(app, "app/models/declared_probe.rbs", &["def self.named: (value: String) -> String"]);
}

#[test]
fn an_argument_nobody_typed_answers_as_ruby_does() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// Nothing calls `unused`, and its default types what it passes on. An `Inner` that `Wrapper` includes stands ahead of `Base`.
#[test]
fn what_a_default_or_a_nested_module_settles_is_kept() {
    let probe = "class DefaultProbe\n  def self.sink(value) = value.to_s\n  def self.unused(x = \"a\") = sink(x)\n  def self.used = sink(\"b\")\nend\n";
    let nested = "module InnerLabel\n  def label(value) = value.to_s\nend\n\nmodule WrapperLabel\n  include InnerLabel\nend\n\nclass NestedBase\n  def label(value) = value.to_s\nend\n\nclass NestedChild < NestedBase\n  include WrapperLabel\n  def label(value) = super\n  def self.run(json) = [new.label(json[\"n\"]), NestedBase.new.label(\"a\"), InnerUser.new.label(\"b\")]\nend\n\nclass InnerUser\n  include InnerLabel\nend\n";
    let app = || emit_and_run::real_blog().write("app/models/default_probe.rb", probe).write("app/models/nested_child.rb", nested);
    assert_lines(app(), "app/models/default_probe.rbs", &["def self.sink: (String value)"]);
    assert_lines(app(), "app/models/nested_base.rbs", &["def label: (String value)"]);
    assert_lines(app(), "app/models/inner_label.rbs", &["def label: (untyped value)"]);
}
