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
    // A method a pass made has no source text to quote, nor has a model's include, which follows its statement.
    use roundhouse::class_body::BodyItem;
    let generated = |s: &&BodyStatement| matches!(s.item, BodyItem::Method(..) | BodyItem::Include(_)) && s.span().file.0 == 0;
    body.iter().filter(|s| !generated(s)).map(|s| text(s.span())).collect()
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
    let own_write = |s: &BodyStatement| s.step().is_none() && matches!(s.item, roundhouse::class_body::BodyItem::Variable(_));
    let between = body.iter().position(own_write).unwrap();
    let (first, second) = (&by_call[..between], &by_call[between + 1..]);
    let steps = |calls: &[Option<(u32, u32)>]| calls.iter().flatten().copied().collect::<Vec<_>>();
    assert!(!steps(first).is_empty() && steps(first).len() == steps(second).len(), "{body:#?}");
    assert!(steps(first).is_sorted() && steps(second).is_sorted(), "{body:#?}");
    assert!(steps(first).last().unwrap().0 < steps(second)[0].0, "{body:#?}");
}

/// A constant a pass gives a class stands where it is written, one written in another's value ahead of that, and
/// one no source wrote ahead of the body.
#[test]
fn an_added_constant_has_its_place() {
    let mut app = ingest(&[("app/services/tally.rb", "class Tally\n  @first = 1\n  LIMIT = [30].freeze\n  @last = 2\nend\n")]);
    let class = app.library_classes.iter_mut().find(|c| c.name.0.as_str() == "Tally").unwrap();
    let (name, limit) = class.constant_at(0).clone();
    let named = |class: &roundhouse::dialect::LibraryClass| class.constants().map(|(name, _)| name.to_string()).collect::<Vec<_>>();
    let mut inner = limit.clone();
    inner.span.start += 1;
    inner.span.end = inner.span.start + 2;
    let mut generated = limit.clone();
    generated.span = roundhouse::span::Span::synthetic();
    class.add_constant("INNER".into(), inner.clone());
    class.add_constant("INNER_NEXT".into(), inner);
    class.add_constant("MADE".into(), generated.clone());
    class.add_constant("MADE_NEXT".into(), generated);
    assert_eq!(named(class), ["MADE", "MADE_NEXT", "INNER", "INNER_NEXT", name.as_str()]);
    let first = class.ran.statements().iter().position(|s| matches!(s.item, roundhouse::class_body::BodyItem::Variable(_)));
    assert_eq!(first, Some(2), "{:#?}", class.ran);
    let made = class.constant_at(0).1.clone();
    class.retain_constants(|(name, _)| name.as_str() != "MADE");
    class.add_constant("MADE_LAST".into(), made);
    assert_eq!(named(class), ["MADE_NEXT", "MADE_LAST", "INNER", "INNER_NEXT", name.as_str()]);
}

/// The file's `Pick` is not the class's: an `include` of the class's names what that one holds, whichever is written last.
/// Of two the file writes, the last counts, and `Outer::Pick` finds neither: Ruby raises a NameError.
#[test]
fn an_included_alias_is_the_classs_own() {
    let class = "class Outer\n  Pick = Left\n  include Pick\nend\n";
    let of_the_file = "Pick = Right\nPick = Left\nclass Outer\n  include Pick\nend\n";
    for (outer, written, held) in [
        (format!("{class}Pick = Right\n"), "Outer::Pick", "Left"),
        (format!("Pick = Right\n{class}"), "Outer::Pick", "Left"),
        (format!("{class}Pick = Right\n"), "Pick", "Right"),
        (of_the_file.to_string(), "Pick", "Left"),
        (of_the_file.to_string(), "Outer::Pick", "Outer::Pick"),
    ] {
        let app = ingest(&[
            ("lib/left.rb", "module Left\n  def who = \"left\"\nend\n"),
            ("lib/right.rb", "module Right\n  def who = \"right\"\nend\n"),
            ("lib/outer.rb", &outer),
            ("lib/other.rb", &format!("class Other\n  include {written}\nend\n")),
        ]);
        for (name, held) in [("Outer", "Left"), ("Other", held)] {
            let class = app.library_classes.iter().find(|c| c.name.0.as_str() == name).unwrap();
            assert_eq!(class.includes().map(|module| module.0.as_str()).collect::<Vec<_>>(), [held], "{name}, {written} of {outer}");
        }
    }
}

/// A Concern the model's own file writes above the `include` runs there too.
#[test]
fn a_nested_concerns_block_runs_at_the_include() {
    let nested = "  module Counted\n    extend ActiveSupport::Concern\n    included do\n      @inside = 10\n    end\n  end\n";
    let app = ingest(&[("app/models/post.rb", &format!("class Post < ApplicationRecord\n{nested}  @above = 1\n  include Counted\n  @below = 2\nend\n"))]);
    assert_eq!(ran(&app, "Post"), ["@above = 1", "include Counted", "@inside = 10", "@below = 2"]);
}

/// An `include` a macro makes, with a module it worked out, is no source's statement, and still the model's.
#[test]
fn a_models_generated_include_is_in_the_list() {
    let mut app = ingest(&[
        ("app/models/concerns/counted.rb", COUNTED),
        ("app/models/post.rb", "class Post < ApplicationRecord\n  LIMIT = 30\n  include Counted\n  def total\n    3\n  end\nend\n"),
    ]);
    let model = app.models.iter_mut().find(|m| m.name.0.as_str() == "Post").unwrap();
    for item in &mut model.body {
        if let roundhouse::dialect::ModelBodyItem::Unknown { expr, .. } = item
            && matches!(&*expr.node, roundhouse::expr::ExprNode::Send { method, .. } if method.as_str() == "include")
        {
            expr.span = roundhouse::span::Span::synthetic();
        }
    }
    let body = statements(&app, "Post");
    let constant = body.iter().position(|s| s.constant().is_some()).expect("LIMIT in the list");
    let include = body.iter().position(|s| s.include().is_some_and(|include| include.module.0.as_str() == "Counted"));
    assert!(constant < include.expect("Counted in the list"), "{body:?}");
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
    assert_eq!(ran(&app, point.name.0.as_str())[0], "include Counted");
}

/// `class_attribute` evaluates its default before it defines the accessors, where the call stands.
#[test]
fn a_class_attributes_default_is_ahead_of_its_accessors() {
    let app = ingest(&[("app/services/gauge.rb", "class Gauge\n  def one = 1\n  class_attribute :level, default: 5\n  @seen = level\nend\n")]);
    let items: Vec<String> = statements(&app, "Gauge").iter().map(|s| match &s.item {
        roundhouse::class_body::BodyItem::Method(m, _) => m.name.to_string(),
        roundhouse::class_body::BodyItem::Variable(_) => "write".to_string(),
        other => format!("{other:?}"),
    }).collect();
    assert_eq!(items, ["one", "write", "write", "level", "level=", "level?", "level", "level=", "level?", "write"]);
}
