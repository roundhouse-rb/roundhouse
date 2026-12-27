//! A model that includes one of the app's modules has its methods on every strict target (#1908), and what no copy of a
//! method can answer is an error of the emit.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/module_methods_app.rs"]
mod module_methods_app;

use roundhouse::project::BuildTarget;

const TARGETS: &[BuildTarget] = &[
    BuildTarget::Rust,
    BuildTarget::Typescript,
    BuildTarget::Go,
    BuildTarget::Python,
    BuildTarget::Crystal,
    BuildTarget::Elixir,
    BuildTarget::Kotlin,
    BuildTarget::Swift,
    BuildTarget::CSharp,
];

#[test]
fn every_strict_target_takes_the_methods_of_a_models_modules() {
    for &target in TARGETS {
        let app = if target == BuildTarget::Elixir { module_methods_app::elixir_app() } else { module_methods_app::app() };
        let (_, errors) = app.emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:?}");
    }
}

/// Elixir's function hands back the record it wrote, so a test that reads its value is reported.
#[test]
fn elixir_reports_the_value_of_a_method_that_writes_its_record() {
    let (_, errors) = module_methods_app::app().emit(BuildTarget::Elixir);
    assert!(errors.len() == 1 && errors[0].contains("the value of `rename`, which writes its record"), "{errors:?}");
}

#[test]
fn what_a_copy_cannot_answer_is_refused() {
    for &target in TARGETS {
        for (words, app) in module_methods_app::refused() {
            let (_, errors) = app.emit(target);
            assert!(errors.iter().any(|e| e.contains(words)), "{target:?}, {words}: {errors:?}");
        }
    }
}

/// The Ruby family keeps the `include`, and Ruby finds the method.
#[test]
fn the_ruby_target_runs_the_same_model_through_its_include() {
    let (emitted, _) = module_methods_app::ruby_app().emit(BuildTarget::Ruby);
    let model = std::fs::read_to_string(emitted.join("app/models/article.rb")).expect("the emitted model");
    assert!(model.contains("include Labelled") && !model.contains("def label"), "{model}");
    module_methods_app::ruby_app().run_test("test/models/article_test.rb").assert_passes();
}

/// `include OrderB; include OrderAb` in a plain class: `OrderAb` leaves `OrderA` and `OrderB` to it (#2278).
#[test]
fn the_ruby_target_includes_a_concerns_own_concerns_as_rails_does() {
    module_methods_app::ruby_app()
        .write("app/models/plain_order.rb", "class PlainOrder\n  include OrderB\n  include OrderAb\nend\n")
        .run_ruby("shown = [PlainOrder.new.both, PlainOrder.ancestors.take(4).map(&:name)].inspect\nraise shown unless shown == '[\"a\", [\"PlainOrder\", \"OrderAb\", \"OrderA\", \"OrderB\"]]'\n")
        .assert_passes();
}

/// The order is written out with each module the class names left in, and not where an argument is computed (#2278).
#[test]
fn a_reordered_include_keeps_what_the_class_wrote() {
    let (emitted, errors) = module_methods_app::ruby_app()
        .write("lib/tracker.rb", "module Tracker\n  def tracked\n    1\n  end\nend\n")
        .write("app/models/plain_order.rb", "class PlainOrder\n  include Tracker\n  include OrderB\n  include OrderAb\n  include Tracker\nend\n")
        .emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let class = std::fs::read_to_string(emitted.join("app/models/plain_order.rb")).expect("the emitted class");
    let includes: Vec<&str> = class.lines().filter_map(|l| l.trim().strip_prefix("include ")).collect();
    assert_eq!(includes, ["Tracker", "OrderB", "OrderA", "OrderAb", "Tracker"], "{class}");
}
