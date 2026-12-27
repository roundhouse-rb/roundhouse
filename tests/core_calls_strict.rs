//! A core call is written as Ruby means it on each strict target, or reported (#604, #602).

#[path = "support/core_calls_app.rs"]
mod core_calls_app;
#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use core_calls_app::{MISSING, NATIVE, RAISES, Row, app, rows};
use roundhouse::project::BuildTarget;

const TARGETS: &[BuildTarget] = &[
    BuildTarget::Typescript,
    BuildTarget::Rust,
    BuildTarget::Go,
    BuildTarget::Python,
    BuildTarget::Crystal,
    BuildTarget::Elixir,
    BuildTarget::Kotlin,
    BuildTarget::CSharp,
];

#[test]
fn ruby_answers_the_rows() {
    let all: Vec<&Row> = NATIVE.iter().chain(MISSING).chain(RAISES).collect();
    let checks: String = all
        .iter()
        .map(|r| format!("found = Article.{}\nraise \"{}: #{{found.inspect}}\" unless found == ({})\n", r.name, r.name, r.answer))
        .collect();
    app(&all).run_ruby(&checks).assert_passes();
}

#[test]
fn every_strict_target_takes_the_rows_it_translates() {
    for &target in TARGETS {
        let (_, errors) = app(&rows(target)).emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:?}");
    }
}

#[test]
fn a_row_with_no_translation_is_reported() {
    for &target in TARGETS {
        for row in NATIVE.iter().chain(MISSING).filter(|r| r.refused.contains(&target)) {
            let (_, errors) = app(&[row]).emit(target);
            assert!(errors.iter().any(|e| e.contains("not supported")), "{target:?} {}: {errors:?}", row.name);
        }
    }
}

/// Swift's own `sort`, `sum` and the like are other methods or none, and nothing here runs what it would write.
#[test]
fn swift_reports_the_calls_it_does_not_translate() {
    for name in ["sort_numbers", "sort_block", "append_size", "gsub_groups", "text_times", "sum_numbers", "greatest", "first_ones", "intersection", "abs_literal"] {
        let row = NATIVE.iter().chain(MISSING).find(|r| r.name == name).expect("a row");
        let (_, errors) = app(&[row]).emit(BuildTarget::Swift);
        assert!(!errors.is_empty(), "{name}");
    }
}
