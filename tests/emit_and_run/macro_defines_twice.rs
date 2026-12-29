//! A method a macro defines twice: what runs between the two definitions calls the first, as in Ruby.

use super::emit_and_run::{self, Overlay};

fn app(files: &[(&str, &str)]) -> Overlay {
    let app = emit_and_run::empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"gauges\" do |t|\n    t.string \"title\"\n  end\nend\n");
    files.iter().fold(app, |app, (path, source)| app.write(path, source))
}

/// Each macro body, and what `[seen, new.value]` is in Ruby.
const CASES: &[(&str, &str)] = &[
    ("define_method(:value) { 1 }; @seen = new.value; define_method(:value) { 2 }", "[1, 2]"),
    ("define_method(:value) { 1 }; @seen = new.value; define_method(:value) { given }", "[1, 3]"),
    ("define_method(:value) { 1 }; @seen = new.value; define_method(:value) { 5 }; @again = new.value; define_method(:value) { 2 }", "[[1, 5], 2]"),
    // Only defined after the use, which calls the inherited one.
    ("@seen = new.value; define_method(:value) { 2 }", "[0, 2]"),
    // Another file wrote these.
    ("define_method(:value, One.instance_method(:value)); @seen = new.value; define_method(:value, Two.instance_method(:value))", "[1, 2]"),
    ("@seen = new.value; define_method(:value, Two.instance_method(:value))", "[0, 2]"),
    // One or both in a String.
    ("class_eval \"def value = 1\"; @seen = new.value; define_method(:value) { 2 }", "[1, 2]"),
    ("define_method(:value) { 1 }; @seen = new.value; class_eval \"def value = 2\"", "[1, 2]"),
    ("class_eval \"def value = 1\"; @seen = new.value; class_eval \"def value = 2\"", "[1, 2]"),
    ("class_eval \"def value = 1\"; define_method(:value) { 2 }; @seen = 0", "[0, 2]"),
    // `private` marks the first alone.
    ("define_method(:value) { 1 }; private :value; @seen = new.respond_to?(:value); define_method(:value) { 2 }", "[false, 2]"),
    // The first one's body is compiled as any other: these need a rewrite, a `super` and its own name.
    ("define_method(:value) { I18n.t(\"hello\") }; @seen = new.value; define_method(:value) { 2 }", "[\"Hello world\", 2]"),
    ("define_method(:value) { super() + 5 }; @seen = new.value; define_method(:value) { 2 }", "[5, 2]"),
    ("define_method(:value) { __method__ }; @seen = new.value; define_method(:value) { 2 }", "[:value, 2]"),
    // A String's instance method is not the class-side one a later statement of the macro calls.
    ("class_eval \"def ready = 1\"; @seen = 0; define_method(:value) { given } if ready", "[0, 3]"),
    // The call between is not typed by the last one alone.
    ("define_method(:value) { \"a\" }; @seen = new.value.present?; define_method(:value) { nil }", "[true, nil]"),
    ("define_method(:value) { \"a\" }; @seen = new.value + \"b\"; define_method(:value) { 2 }", "[\"ab\", 2]"),
];

#[test]
fn a_use_between_two_definitions_calls_the_first() {
    let mut files = vec![
        ("config/locales/en.yml".to_string(), "en:\n  hello: Hello world\n".to_string()),
        ("app/services/base.rb".to_string(), "class Base\n  def value = 0\nend\n".to_string()),
        ("app/services/one.rb".to_string(), "module One\n  def value = 1\nend\n".to_string()),
        ("app/services/two.rb".to_string(), "module Two\n  def value = 2\nend\n".to_string()),
    ];
    let mut script = "apart = []\n".to_string();
    for (index, (body, want)) in CASES.iter().enumerate() {
        let body = body.replace("; ", "\n    ");
        files.push((
            format!("app/services/gauge{index}.rb"),
            format!("class Gauge{index} < Base\n  def self.install(given)\n    {body}\n  end\n  def self.seen = @again ? [@seen, @again] : @seen\n  def self.ready = true\n  install 3\nend\n"),
        ));
        script += &format!("got = [Gauge{index}.seen, Gauge{index}.new.value].inspect\napart << [{index}, {want:?}, got] unless got == {want:?}\n");
    }
    script += "raise \"case, want, got: #{apart}\" unless apart.empty?\n";
    let files: Vec<(&str, &str)> = files.iter().map(|(path, source)| (path.as_str(), source.as_str())).collect();
    app(&files).run_ruby(&script).assert_passes();
}

/// A model's body does not keep the first definition, so the call is reported, a String's `def` included.
#[test]
fn a_models_macro_that_defines_a_name_twice_is_reported() {
    for first in ["define_method(:value) { 1 }", "class_eval \"def value = 1\""] {
        let base = format!("class Macros < ApplicationRecord\n  self.abstract_class = true\n  def self.install(given)\n    {first}\n    @seen = 0\n    define_method(:value) {{ 2 }}\n  end\nend\n");
        let (_tree, errors) = app(&[
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
            ("app/models/macros.rb", &base),
            ("app/models/gauge.rb", "class Gauge < Macros\n  install 2\nend\n"),
        ])
        .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("`value` is defined twice")), "{first}: {errors:#?}");
    }
}

/// A constant the replaced definition reads is there when the class loads: its own nested class, and another file's.
#[test]
fn what_a_replaced_body_reads_is_loaded_ahead_of_the_call() {
    let gauge = "class Gauge\n  class Nested\n    VALUE = 7\n  end\n  def self.install(given)\n    define_singleton_method(:part) { Nested::VALUE + Rate::BASE }\n    define_singleton_method(:value) { part }\n    @seen = value\n    define_singleton_method(:part) { given }\n  end\n  def self.seen = @seen\n  install 2\nend\n";
    app(&[("app/services/gauge.rb", gauge), ("app/services/rate.rb", "class Rate\n  BASE = 20\nend\n")])
        .run_ruby("got = [Gauge.seen, Gauge.value]\nraise got.inspect unless got == [27, 2]\n")
        .assert_passes();
}

/// What the first definition cannot do is reported, though a later one replaces it.
#[test]
fn an_unsupported_replaced_body_is_reported() {
    let gauge = "class Gauge\n  def self.install(given)\n    define_method(:value) { ObjectSpace.count_objects }\n    @seen = new.value\n    define_method(:value) { given }\n  end\n  install 2\nend\n";
    let (_tree, errors) = app(&[("app/services/gauge.rb", gauge)]).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("ObjectSpace")), "{errors:#?}");
}

/// With nothing between the two, a model has only the last one to keep.
#[test]
fn a_models_macro_that_defines_a_name_twice_in_a_row_keeps_the_last() {
    app(&[
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
        ("app/models/macros.rb", "class Macros < ApplicationRecord\n  self.abstract_class = true\n  def self.install(given)\n    define_method(:value) { 1 }\n    define_method(:value) { given }\n  end\nend\n"),
        ("app/models/gauge.rb", "class Gauge < Macros\n  install 2\nend\n"),
    ])
    .run_ruby("got = Gauge.new.value\nraise got.inspect unless got == 2\n")
    .assert_passes();
}

/// The name a replaced definition has while it is compiled is written nowhere, and its signature is not the class's.
#[test]
fn the_hidden_name_is_not_written() {
    let gauge = "class Gauge\n  def self.install(given)\n    define_method(:value) { 1 }\n    @seen = new.value\n    define_method(:value) { given }\n  end\n  install 2\nend\n";
    for target in [roundhouse::project::BuildTarget::Ruby, roundhouse::project::BuildTarget::Spinel] {
        let (tree, _errors) = app(&[("app/services/gauge.rb", gauge)]).emit(target);
        let read = |path: &str| std::fs::read_to_string(tree.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let source = read("app/models/gauge.rb");
        assert_eq!(source.matches("def value").count(), 2, "{source}");
        assert!(!source.contains("__roundhouse_replaced"), "{source}");
        if target == roundhouse::project::BuildTarget::Spinel {
            let sig = read("app/models/gauge.rbs");
            assert_eq!(sig.matches("def value").count(), 1, "{sig}");
            assert!(!sig.contains("__roundhouse_replaced"), "{sig}");
        }
    }
}
