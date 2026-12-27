//! `LibraryClass::ran`: what ran on a class, in the order Ruby runs it, whichever file or list holds it.
use roundhouse::app::App;
use roundhouse::class_body::BodyStatement;
use std::path::PathBuf;

fn ingest(files: &[(&str, &str)]) -> App {
    let tree = [("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"posts\" do |t|\n    t.string \"title\"\n  end\nend\n")]
        .iter()
        .chain(files)
        .map(|(path, source)| (PathBuf::from(path), source.as_bytes().to_vec()))
        .collect();
    roundhouse::ingest::ingest_app_from_tree(tree).unwrap()
}

fn statements(app: &App, class: &str) -> Vec<BodyStatement> {
    let model = app.models.iter().find(|m| m.name.0.as_str() == class).map(roundhouse::class_body::of_model);
    model.unwrap_or_else(|| app.library_classes.iter().find(|c| c.name.0.as_str() == class).unwrap().ran.clone()).into_statements()
}

/// The source text of each statement in `class`'s list, on one line.
fn ran(app: &App, class: &str) -> Vec<String> {
    let body = statements(app, class);
    let text = |span: roundhouse::span::Span| {
        let source = &app.sources[span.file.0 as usize - 1].text;
        source[span.start as usize..span.end as usize].split_whitespace().collect::<Vec<_>>().join(" ")
    };
    body.iter().map(|s| text(s.span())).collect()
}

const COUNTED: &str = "module Counted\n  extend ActiveSupport::Concern\n\n  included do\n    @inside = 10\n    @second = 20\n  end\nend\n";

/// A block runs at the `include`, not where its own file's offsets fall.
#[test]
fn a_concerns_block_runs_at_the_include() {
    let filler = "  # Moves the class's statements past the block's offsets.\n".repeat(5);
    for filler in ["", filler.as_str()] {
        let app = ingest(&[
            ("app/services/counted.rb", COUNTED),
            ("app/services/tally.rb", &format!("class Tally\n{filler}  @above = 1\n  include Counted\n  @below = 2\n  LIMIT = 30\n  def total\n    3\n  end\nend\n")),
        ]);
        assert_eq!(ran(&app, "Tally"), ["@above = 1", "include Counted", "@inside = 10", "@second = 20", "@below = 2", "30", "total"]);
    }
}

/// A model's statements are in the one list too, among them those no `LibraryClass` list has.
#[test]
fn a_models_declarations_are_in_the_list() {
    let app = ingest(&[("app/models/post.rb", "class Post < ApplicationRecord\n  LIMIT = 30\n  validates :title, presence: true\n  @seen = 1\n  def total\n    3\n  end\nend\n")]);
    assert_eq!(ran(&app, "Post"), ["30", "validates :title, presence: true", "@seen = 1", "total"]);
}

/// Two calls of a macro run its one written body twice, each at its own call.
#[test]
fn a_macros_statements_run_at_each_call() {
    let app = ingest(&[(
        "app/services/gauge.rb",
        "class Gauge\n  def self.install(name, given)\n    @value = given\n    held = @value.to_s\n    define_method(name) { [given, held] }\n  end\n\n  install :one, 1\n  @between = 5\n  install :two, 2\nend\n",
    )]);
    let body = statements(&app, "Gauge");
    let by_call: Vec<Option<(u32, u32)>> = body.iter().map(|s| s.step().map(|step| (step.at.start, step.index))).collect();
    let between = ran(&app, "Gauge").iter().position(|s| s == "@between = 5").unwrap();
    let (first, second) = (&by_call[..between], &by_call[between + 1..]);
    let steps = |calls: &[Option<(u32, u32)>]| calls.iter().flatten().copied().collect::<Vec<_>>();
    assert!(!steps(first).is_empty() && steps(first).len() == steps(second).len(), "{body:#?}");
    assert!(steps(first).is_sorted() && steps(second).is_sorted(), "{body:#?}");
    assert!(steps(first).last().unwrap().0 < steps(second)[0].0, "{body:#?}");
}

/// What a pass adds and does not record is named, until it records it.
#[test]
fn an_unrecorded_statement_is_found() {
    let mut app = ingest(&[("app/services/tally.rb", "class Tally\n  @first = 1\n  LIMIT = 30\n  @last = 2\nend\n")]);
    let class = app.library_classes.iter_mut().find(|c| c.name.0.as_str() == "Tally").unwrap();
    let kinds = |class: &roundhouse::dialect::LibraryClass| roundhouse::class_body::unrecorded(class).map(|(kind, _)| kind).collect::<Vec<_>>();
    assert!(kinds(class).is_empty());
    let mut kept = std::mem::take(&mut class.ran).into_statements();
    kept.remove(1);
    class.ran.extend(kept);
    assert_eq!(kinds(class), ["constant"]);
    roundhouse::class_body::record(class);
    assert!(kinds(class).is_empty());
    assert_eq!(ran(&app, "Tally"), ["@first = 1", "30", "@last = 2"]);
}

/// A Concern the model's own file writes above the `include` runs there too.
#[test]
fn a_nested_concerns_block_runs_at_the_include() {
    let nested = "  module Counted\n    extend ActiveSupport::Concern\n    included do\n      @inside = 10\n    end\n  end\n";
    let app = ingest(&[("app/models/post.rb", &format!("class Post < ApplicationRecord\n{nested}  @above = 1\n  include Counted\n  @below = 2\nend\n"))]);
    assert_eq!(ran(&app, "Post"), ["@above = 1", "include Counted", "@inside = 10", "@below = 2"]);
}

/// A method a macro defines stands among its statements where the macro defines it.
#[test]
fn a_macros_methods_run_where_it_defines_them() {
    let labels = "module Labels\n  def label = 1\nend\n";
    for (parent, path, define) in [
        ("", "app/services", "class_eval { def label = 1 }"),
        ("", "app/services", "define_method(:label, Labels.instance_method(:label))"),
        (" < ApplicationRecord", "app/models", "define_method(:label, Labels.instance_method(:label))"),
    ] {
        let install = format!("  def self.install(given)\n    @first = given.to_s\n    {define}\n    @second = given.to_s\n    define_method(:held) {{ given }}\n  end\n");
        let app = if parent.is_empty() {
            ingest(&[("app/services/labels.rb", labels), (&format!("{path}/gauge.rb"), &format!("class Gauge\n{install}\n  install 1\nend\n"))])
        } else {
            // A model expands the macros it inherits.
            ingest(&[
                ("app/services/labels.rb", labels),
                (&format!("{path}/base.rb"), &format!("class Base{parent}\n  self.abstract_class = true\n{install}end\n")),
                (&format!("{path}/gauge.rb"), "class Gauge < Base\n  install 1\nend\n"),
            ])
        };
        let ran = ran(&app, "Gauge");
        let label = ran.iter().position(|s| s == "label").unwrap_or_else(|| panic!("{path} {define}: {ran:?}"));
        // A write a macro ran has the place of its call, with no text.
        assert_eq!((ran.get(label.wrapping_sub(1)).map(String::as_str), ran.get(label + 1).map(String::as_str)), (Some(""), Some("")), "{path} {define}: {ran:?}");
    }
}

/// A `Data.define` block's `include` is recorded, ahead of what the Concern it brings runs.
#[test]
fn a_data_blocks_include_is_recorded() {
    let app = ingest(&[
        ("app/models/concerns/counted.rb", COUNTED),
        ("app/services/shape.rb", "class Shape\n  Point = Data.define(:x) do\n    include Counted\n  end\nend\n"),
    ]);
    let point = app.library_classes.iter().find(|c| c.name.0.as_str().ends_with("Point")).unwrap();
    assert_eq!(roundhouse::class_body::unrecorded(point).count(), 0);
    assert_eq!(ran(&app, point.name.0.as_str())[0], "include Counted");
}
