//! `if:` / `unless:` on a controller filter given an array (#682): every
//! `if:` must hold and no `unless:` may, whichever of Symbols and lambdas
//! name them. The conditions used to be dropped, so the filter ran on every
//! request. The test files below pass unchanged in the generated blog on
//! Rails 8.1.4 (`bin/rails test`). A String condition, for which Rails
//! raises ArgumentError as the class loads, and one ingest cannot read are
//! ingest gaps.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::ingest::{ingest_app_from_tree, survey};

const PREDICATES: &str = r##"
  def index = head(:ok)

  private

  def a? = asked("a")
  def b? = asked("b")
  def c? = asked("c")

  def asked(name)
    @asked = "#{@asked}#{name}"
    params[name] == "1"
  end

  def mark(name)
    response.headers["X-Ran"] = [ response.headers["X-Ran"], name ].compact.join(" ")
  end
"##;

fn controller(name: &str, filters: &str, methods: &str) -> String {
    format!("class {name}Controller < ApplicationController\n{filters}{PREDICATES}{methods}end\n")
}

fn test_file(name: &str, path: &str, header: &str, rows: &str) -> String {
    format!(
        r#"require "test_helper"

class {name}ControllerTest < ActionDispatch::IntegrationTest
{rows}
  def ran(query)
    get "{path}?#{{query}}"
    assert_response :success
    response.headers["{header}"].to_s
  end
end
"#
    )
}

fn app(name: &str, path: &str, controller: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            &format!("  root \"articles#index\"\n  get \"{path}\", to: \"{name}#index\"\n"),
        )
        .write(&format!("app/controllers/{name}_controller.rb"), controller)
}

fn run(class: &str, header: &str, filters: &str, methods: &str, rows: &str) {
    let name = class.to_lowercase();
    let path = format!("/{name}");
    let test = format!("test/controllers/{name}_controller_test.rb");
    app(&name, &path, &controller(class, filters, methods))
        .write(&test, &test_file(class, &path, header, rows))
        .run_test(&test)
        .assert_passes();
}

#[test]
fn a_block_filter_runs_only_when_its_condition_list_allows_it() {
    run(
        "Widgets",
        "X-Ran",
        r#"  before_action(if: [ :a?, :b? ]) { mark("if") }
  before_action(unless: [ :a?, :b? ]) { mark("unless") }
  before_action(if: %i[a?], unless: [ :b?, -> { params[:c] == "1" } ]) { mark("both") }
  before_action(only: :index, if: [ -> { params[:a] == "1" }, :c? ]) { mark("mixed") }
  before_action -> { mark("lambda") }, if: [ :b?, ->(controller) { controller.params[:c] == "1" } ]
  before_action(if: [], unless: nil) { mark("always") }
"#,
        "",
        r#"  test "each filter reads its own list" do
    assert_equal "unless always", ran("")
    assert_equal "both always", ran("a=1")
    assert_equal "always", ran("b=1")
    assert_equal "unless always", ran("c=1")
    assert_equal "if always", ran("a=1&b=1")
    assert_equal "mixed always", ran("a=1&c=1")
    assert_equal "lambda always", ran("b=1&c=1")
    assert_equal "if mixed lambda always", ran("a=1&b=1&c=1")
  end
"#,
    );
}

#[test]
fn after_prepended_and_around_blocks_read_the_same_lists() {
    run(
        "Gadgets",
        "X-Ran",
        r#"  after_action(if: [ :a?, :b? ]) { mark("after") }
  before_action { mark("plain") }
  prepend_before_action(unless: [ :a?, :b? ]) { mark("first") }
  around_action(if: [ :b?, :c? ]) { |_controller, action| mark("around"); action.call }
"#,
        "",
        r#"  test "each filter reads its own list" do
    assert_equal "first plain", ran("")
    assert_equal "plain", ran("a=1")
    assert_equal "plain after", ran("a=1&b=1")
    assert_equal "first plain", ran("c=1")
    assert_equal "plain around", ran("b=1&c=1")
    assert_equal "plain around after", ran("a=1&b=1&c=1")
  end
"#,
    );
}

/// Rails appends a skip's conditions to the opposite option of the filter it names, so any one of its `if:` skips it.
#[test]
fn a_named_filter_and_its_skip_read_the_same_lists() {
    run(
        "Gizmos",
        "X-Ran",
        r#"  before_action :one, if: [ :a?, :b? ]
  before_action :two, :three, unless: [ :a?, -> { b? } ]
  before_action :four
  skip_before_action :four, if: [ :a?, :b? ]
  before_action :five
  skip_before_action :five, unless: [ :a?, :b? ]
  before_action :six
  skip_before_action :six, if: [ :a? ], unless: [ :b? ]
"#,
        "\n  def one = mark(\"one\")\n  def two = mark(\"two\")\n  def three = mark(\"three\")\n  def four = mark(\"four\")\n  def five = mark(\"five\")\n  def six = mark(\"six\")\n",
        r#"  test "each filter reads its own list" do
    assert_equal "two three four", ran("")
    assert_equal "", ran("a=1")
    assert_equal "six", ran("b=1")
    assert_equal "one five", ran("a=1&b=1")
  end
"#,
    );
}

#[test]
fn conditions_are_asked_in_order_until_one_decides() {
    run(
        "Orders",
        "X-Asked",
        r#"  before_action(if: [ :a?, :b? ], unless: :c?) { }
  after_action { response.headers["X-Asked"] = @asked.to_s }
"#,
        "",
        r#"  test "a condition after the deciding one is not asked" do
    assert_equal "a", ran("b=1&c=1")
    assert_equal "ab", ran("a=1")
    assert_equal "abc", ran("a=1&b=1")
  end
"#,
    );
}

type Files<'a> = &'a [(&'a str, &'a str)];

fn ingest_files(files: Files<'_>) -> (Result<(), String>, Vec<String>) {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        ("config/routes.rb", "Rails.application.routes.draw do\n  get \"/widgets\", to: \"widgets#index\"\nend\n"),
    ]
    .iter()
    .chain(files)
    .map(|(path, source)| (PathBuf::from(path), source.as_bytes().to_vec()))
    .collect();
    let strict = ingest_app_from_tree(tree.clone()).map(|_| ()).map_err(|e| e.to_string());
    survey::activate();
    let surveyed = ingest_app_from_tree(tree);
    let gaps = survey::drain();
    surveyed.expect("survey ingest");
    (strict, gaps.iter().map(|gap| gap.to_string()).collect())
}

fn ingest(filter: &str) -> (Result<(), String>, Vec<String>) {
    let source = controller("Widgets", &format!("  LIST = [ :a?, :b? ]\n  {filter}\n"), "");
    ingest_files(&[("app/controllers/widgets_controller.rb", &source)])
}

#[test]
fn a_condition_rails_rejects_or_ingest_cannot_read_is_a_gap() {
    for macro_name in ["before_action", "after_action", "prepend_before_action"] {
        for (options, why) in [
            ("if: \"a?\"", "Rails raises ArgumentError"),
            ("unless: \"a?\"", "Rails raises ArgumentError"),
            ("if: [ :a?, \"b?\" ]", "Rails raises ArgumentError"),
            ("if: LIST", "refused rather than silently run"),
            ("if: [ *LIST ]", "refused rather than silently run"),
            ("if: -> { return true if a?; b? }", "refused rather than silently run"),
            ("if: [ -> { break false } ]", "refused rather than silently run"),
            ("if: [ ->(unused = (@allow = true)) { @allow } ]", "refused rather than silently run"),
            ("**options", "refused rather than silently run"),
        ] {
            for filter in [
                format!("{macro_name}({options}) {{ mark(\"x\") }}"),
                format!("{macro_name} -> {{ mark(\"x\") }}, {options}"),
                format!("{macro_name} :a?, {options}"),
            ] {
                let (strict, gaps) = ingest(&filter);
                assert!(strict.as_ref().is_err_and(|e| e.contains(why)), "{filter}: {strict:?}");
                assert_eq!(gaps.iter().filter(|gap| gap.contains(why)).count(), 1, "{filter}: {gaps:#?}");
            }
        }
    }
}

#[test]
fn a_block_filters_options_merged_from_a_splat_are_a_gap() {
    for options in ["**{ if: :a? }, only: :index", "only: :index, **{ if: [ :a?, :b? ] }"] {
        let (strict, gaps) = ingest(&format!("before_action({options}) {{ mark(\"x\") }}"));
        assert!(strict.as_ref().is_err_and(|e| e.contains("refused rather than silently run")), "{options}: {strict:?}");
        assert_eq!(gaps.iter().filter(|gap| gap.contains("refused rather than silently run")).count(), 1, "{options}: {gaps:#?}");
    }
    assert_eq!(ingest("before_action :a?, **{ if: :b? }, only: :index"), (Ok(()), Vec::new()));
}

#[test]
fn a_concerns_unread_condition_is_one_gap_however_many_controllers_include_it() {
    for (filter, why) in [
        ("before_action :mark_all, if: LIST", "refused rather than silently run"),
        ("before_action(if: LIST) { mark_all }", "refused rather than silently run"),
        ("before_action :mark_all, unless: \"a?\"", "Rails raises ArgumentError"),
    ] {
        let concern = format!(
            "module Markable\n  extend ActiveSupport::Concern\n\n  included do\n    {filter}\n  end\n\n  def mark_all = nil\nend\n"
        );
        let include = "  include Markable\n";
        let (strict, gaps) = ingest_files(&[
            ("app/controllers/concerns/markable.rb", &concern),
            ("app/controllers/widgets_controller.rb", &controller("Widgets", include, "")),
            ("app/controllers/gadgets_controller.rb", &controller("Gadgets", include, "")),
        ]);
        assert!(strict.as_ref().is_err_and(|e| e.contains(why)), "{filter}: {strict:?}");
        assert_eq!(gaps.iter().filter(|gap| gap.contains(why)).count(), 1, "{filter}: {gaps:#?}");
    }
}

#[test]
fn an_option_rails_reads_as_no_condition_is_not_a_gap() {
    for options in ["if: nil", "if: false", "unless: []", "if: \"\"", "\"if\" => :a?", "{ if: :a? }", "**{ if: :a? }"] {
        for filter in [format!("before_action({options}) {{ mark(\"x\") }}"), format!("before_action :a?, {options}")] {
            assert_eq!(ingest(&filter), (Ok(()), Vec::new()), "{filter}");
        }
    }
}

/// A typed target reads `a || b` as a nil default, so an `unless:` list
/// written that way lost every condition after the first.
#[test]
fn an_unless_list_keeps_every_condition_on_typed_targets() {
    use roundhouse::project::BuildTarget;
    for (target, path) in [
        (BuildTarget::Rust, "src/controllers/widgets_controller.rs"),
        (BuildTarget::Typescript, "app/controllers/widgets_controller.ts"),
    ] {
        let (emitted, errors) = emit_and_run::real_blog()
            .edit(
                "config/routes.rb",
                "  root \"articles#index\"\n",
                "  root \"articles#index\"\n  get \"/widgets\" => \"widgets#index\"\n",
            )
            .write(
                "app/controllers/widgets_controller.rb",
                "class WidgetsController < ApplicationController\n  before_action(unless: [ -> { action_name == \"first\" }, -> { action_name == \"second\" } ]) { @seen = \"1\" }\n\n  def index\n    head :ok\n  end\nend\n",
            )
            .emit(target);
        assert!(errors.is_empty(), "{errors:?}");
        let source = std::fs::read_to_string(emitted.join(path)).expect("controller emitted");
        let guard = source.lines().find(|line| line.contains("\"first\"")).expect("the filter's guard");
        assert!(guard.contains("\"second\"") && !guard.contains("||"), "{guard}");
    }
}
