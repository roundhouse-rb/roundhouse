//! Python toolchain integration test — Phase 1 forcing function.
//!
//! Generates the emitted Python project and runs `python -m compileall`
//! over the models package to verify syntax. Python's dynamic
//! late-binding means undefined names don't fail compile (they fail at
//! run time), so compileall is the honest pre-test check available
//! without third-party tools.
//!
//! Marked `#[ignore]`. Explicit:
//!
//!     cargo test --test python_toolchain -- --ignored --nocapture

#[path = "support/scratch.rs"]
mod scratch;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/app_helpers_app.rs"]
#[allow(dead_code)]
mod app_helpers_app;
#[path = "support/active_storage_tables_app.rs"]
#[allow(dead_code)]
mod active_storage_tables_app;
#[path = "support/core_calls_app.rs"]
#[allow(dead_code)]
mod core_calls_app;
#[path = "support/safe_navigation_app.rs"]
#[allow(dead_code)]
mod safe_navigation_app;
#[path = "support/own_to_param_app.rs"]
#[allow(dead_code)]
mod own_to_param_app;
#[path = "support/module_methods_app.rs"]
#[allow(dead_code)]
mod module_methods_app;
#[path = "support/record_time_iso8601_app.rs"]
#[allow(dead_code)]
mod record_time_iso8601_app;
#[path = "support/content_tag_options.rs"]
#[allow(dead_code)]
mod content_tag_options;
#[path = "support/link_to_if_eval_order.rs"]
#[allow(dead_code)]
mod link_to_if_eval_order;
#[path = "support/simple_format.rs"]
mod simple_format;
#[path = "support/link_to_computed_url.rs"]
mod link_to_computed_url;
#[path = "support/nested_route_helper_record.rs"]
#[allow(dead_code)]
mod nested_route_helper_record;
#[path = "support/ivar_named_local.rs"]
#[allow(dead_code)]
mod ivar_named_local;
#[path = "support/record_if_condition.rs"]
#[allow(dead_code)]
mod record_if_condition;
#[path = "support/condition_assign.rs"]
#[allow(dead_code)]
mod condition_assign;
#[path = "support/class_lists.rs"]
#[allow(dead_code)]
mod class_lists;
#[path = "support/link_to_template_local.rs"]
#[allow(dead_code)]
mod link_to_template_local;
#[path = "support/each_no_param.rs"]
#[allow(dead_code)]
mod each_no_param;
#[path = "support/view_unless_no_else.rs"]
#[allow(dead_code)]
mod view_unless_no_else;
#[path = "support/python_map_statements.rs"]
#[allow(dead_code)]
mod python_map_statements;
#[path = "support/nilable_string_view.rs"]
#[allow(dead_code)]
mod nilable_string_view;
#[path = "support/each_receiver_once.rs"]
#[allow(dead_code)]
mod each_receiver_once;
#[path = "support/join_nil.rs"]
#[allow(dead_code)]
mod join_nil;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;

use roundhouse::emit::python;
use roundhouse::ingest::ingest_app;

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-python-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    // Emit from the post-analyze lowered IR, as `roundhouse --target python` does
    roundhouse::session::analyze_and_lower(&mut app);
    let files = python::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

fn assert_python_compiles(fixture: &str, scratch: &Path) {
    // Compile-check the whole `app/` package. Phase 4c brought
    // controllers + the http stub under compileall; earlier phases
    // scoped this to `app/models.py`.
    let output = Command::new("python3")
        .arg("-m")
        .arg("compileall")
        .arg("-q")
        .arg("app/")
        .current_dir(scratch)
        .output()
        .expect("run python compileall");

    assert!(
        output.status.success(),
        "python compileall failed on emitted {fixture} at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn tiny_blog_python_compile_passes() {
    let fixture = Path::new("fixtures/tiny-blog");
    let scratch = scratch_dir("tiny-blog");
    generate_project(fixture, &scratch);
    assert_python_compiles("tiny-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_python_compile_passes() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog");
    generate_project(fixture, &scratch);
    assert_python_compiles("real-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_python_unittest_passes() {
    // Phase 2 forcing function: emit real-blog, run `python -m
    // unittest discover tests`, assert zero failures. Phase-3 tests
    // are @unittest.skip'd.
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog");
    generate_project(fixture, &scratch);

    let output = Command::new("python3")
        .arg("-m")
        .arg("unittest")
        .arg("discover")
        .arg("-s")
        .arg("tests")
        .arg("-t")
        .arg(".")
        .current_dir(&scratch)
        .output()
        .expect("run python unittest");

    assert!(
        output.status.success(),
        "python unittest failed on emitted real-blog at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn real_blog_i18n_locales_run() {
    // The answers `emit_and_run::i18n_locales` checks on CRuby, but for a String
    // locale named in an error: Python has no Symbol apart from str, so `"de"` shows as `:de`.
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("probe.py"), r#"from app.v2.models import Article
from app.i18n_locale import I18n, InvalidLocale

def expect(what, got, want):
    if got != want:
        raise AssertionError(f"{what}: {got!r}")

expect("lookups", Article.lookups(), ["Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"])
expect("polish", Article.polish(), ["1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"])
expect("restored", I18n.locale(), "en")
expect("named", [Article.named("pl"), Article.named("en"), Article.named(None)], ["Cześć", "Hello", "Hello"])
expect("dynamic", [Article.probe_key("greet"), Article.only_key("xx")], ["Hello", "Translation missing: en.probe.only_xx"])
try:
    Article.named("de")
    raise AssertionError("no raise")
except InvalidLocale as e:
    expect("named de", str(e), ":de is not a valid locale")
print("locales passed")
"#).expect("write probe");
    let output = Command::new("python3").arg("probe.py").current_dir(&emitted).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("locales passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
#[ignore]
fn real_blog_record_slice_runs() {
    // The answers `emit_and_run::record_slice` checks on CRuby.
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("probe.py"), r#"from app.v2.models import Article

got = Article.sliced()
if got != ["2", "Sliced", "7", "1", "Other", "3", "Bound", "5", "4", "A comment body."]:
    raise AssertionError(f"sliced: {got!r}")
print("slice passed")
"#).expect("write probe");
    let output = Command::new("python3").arg("probe.py").current_dir(&emitted).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("slice passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A non-block `content_tag` with options renders as Rails 8.1.4 does
/// (#1780): the app's integration test, run by `unittest`. Python's
/// test emit spells `include?` as a missing `include_p`; the probe uses `in`.
#[test]
#[ignore]
fn content_tag_with_options_renders() {
    let (emitted, errors) = content_tag_options::app(content_tag_options::VIEW).emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1862: `link_to_if` / `link_to_unless` evaluate the url when no link
/// is made, and the generated view still builds and renders as Rails
/// (`link_to_if_eval_order::STRICT_VIEW`): the app's integration test, run by `unittest`.
#[test]
#[ignore]
fn link_to_if_evaluates_its_url_and_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(link_to_if_eval_order::STRICT_VIEW, link_to_if_eval_order::STRICT_RENDERS).emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1861: `simple_format` with `sanitize: false` renders as Rails 8.1.4
/// does, multibyte texts included (`simple_format::VIEW`): the app's integration test, run by `unittest`.
#[test]
#[ignore]
fn simple_format_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(simple_format::VIEW, simple_format::RENDERS).emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1865: `link_to` with a url the template computes renders as Rails
/// 8.1.4 does (`link_to_computed_url::VIEW`).
#[test]
#[ignore]
fn link_to_computed_url_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(link_to_computed_url::VIEW, link_to_computed_url::RENDERS).emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1890: a record handed to a route helper inside an output
/// expression renders as Rails 8.1.4 does
/// (`nested_route_helper_record::VIEW`).
#[test]
#[ignore]
fn nested_route_helper_record_renders() {
    let (emitted, errors) = nested_route_helper_record::strict_app().0.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// A template local assigned from the ivar of its own name renders as
/// Rails 8.1.4 does (`ivar_named_local::VIEW`).
#[test]
#[ignore]
fn ivar_named_local_renders() {
    let (emitted, errors) = ivar_named_local::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1909: a record as an `if` condition renders as Rails 8.1.4 does
/// (`record_if_condition::VIEW`).
#[test]
#[ignore]
fn record_if_condition_renders() {
    let (emitted, errors) = record_if_condition::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1898: a record in a local the template assigns, handed to
/// `link_to`'s url helper, renders as Rails 8.1.4 does
/// (`link_to_template_local::VIEW`).
#[test]
#[ignore]
fn link_to_template_local_renders() {
    let (emitted, errors) = link_to_template_local::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1910: a block with no parameter renders as Rails 8.1.4 does
/// (`each_no_param::VIEW`).
#[test]
#[ignore]
fn each_no_param_renders() {
    let (emitted, errors) = each_no_param::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// An empty `map` block maps each element to nil, as Rails 8.1.4
/// does (`each_no_param::EMPTY_MAP_VIEW`).
#[test]
#[ignore]
fn each_no_param_empty_map_renders() {
    let (emitted, errors) = each_no_param::strict_empty_map_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1910: a `map` block with no parameter whose body is more than one
/// statement is refused, as before, rather than emitted into a
/// comprehension, which takes only an expression
/// (`each_no_param::MAP_STATEMENTS_VIEW`).
#[test]
fn each_no_param_map_statements_are_refused() {
    let (_emitted, errors) = each_no_param::strict_map_statements_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.iter().any(|e| e.contains("map-block not supported (python)")), "{errors:?}");
}

/// #1939: a `map` block whose body is several statements is refused,
/// not written into a comprehension that isn't Python
/// (`python_map_statements::VIEW`).
#[test]
fn python_map_statements_are_refused() {
    let (_emitted, errors) = python_map_statements::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.iter().any(|e| e.contains("map-block not supported (python)")), "{errors:?}");
}

/// An assignment in a comprehension's list, at any depth, is refused: Python takes no `:=` there.
#[test]
fn python_map_over_an_assignment_is_refused() {
    let app = emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        "class Article < ApplicationRecord\n  def nested = [[1].map { |i| x = 2 }].map { |a| a }\n\n  def own = [1].map { |i| [2].map { |j| i = j } }\n\n",
    );
    let (_emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.iter().filter(|e| e.contains("map-block not supported (python)")).count() >= 2, "{errors:?}");
}

/// A lambda that assigns a local of the method around it is refused: Python's `:=` there binds a new one.
#[test]
fn python_lambda_assigning_an_outer_local_is_refused() {
    let app = emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "class Article < ApplicationRecord\n",
        "class Article < ApplicationRecord\n  def outer\n    x = 9\n    f = -> { [x, (x = 1)].join(\",\") }\n    f.call\n  end\n\n",
    );
    let (_emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.iter().any(|e| e.contains("a lambda assigns a local")), "{errors:?}");
}

/// #1910: a block whose only parameter is a rest (`|*args|`) is refused,
/// as before, not emitted as a loop or comprehension over `_`
/// (`each_no_param::REST_VIEW`).
#[test]
fn each_no_param_rest_blocks_are_refused() {
    let (_emitted, errors) = each_no_param::strict_rest_app().emit(roundhouse::project::BuildTarget::Python);
    for kind in ["each-block", "map-block"] {
        assert!(errors.iter().any(|e| e.contains(&format!("{kind} not supported (python)"))), "{kind}: {errors:?}");
    }
}

/// #1921: an `unless` with no `else` in a view renders as Rails 8.1.4
/// does (`view_unless_no_else::VIEW`).
#[test]
#[ignore]
fn view_unless_no_else_renders() {
    let (emitted, errors) = view_unless_no_else::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1937: a view reading a nullable string column with `==`, `!=`,
/// `empty?` and `length` renders as Rails 8.1.4 does
/// (`nilable_string_view::VIEW`).
#[test]
#[ignore]
fn nilable_string_view_renders() {
    let (emitted, errors) = nilable_string_view::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1937: `==` and `!=` on a nullable string column evaluate each
/// operand once, left then right, as Rails 8.1.4 does
/// (`nilable_string_view::EFFECT_VIEW`, title present).
#[test]
#[ignore]
fn nilable_string_view_effect_renders() {
    let (emitted, errors) = nilable_string_view::strict_effect_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1937: with the column nil, `==` and `!=` render as Rails 8.1.4
/// does (`nilable_string_view::NIL_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_renders() {
    let (emitted, errors) = nilable_string_view::strict_nil_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1937: the same operands with a nil title: the right operand still
/// runs, as in Rails 8.1.4 (`nilable_string_view::EFFECT_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_effect_renders() {
    let (emitted, errors) = nilable_string_view::strict_nil_effect_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1946: `each` runs a receiver with an effect once, as Rails 8.1.4
/// does (`each_receiver_once::VIEW`).
#[test]
#[ignore]
fn each_receiver_once_renders() {
    let (emitted, errors) = each_receiver_once::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1949: `join` reads a nil element as an empty string, as Rails 8.1.4
/// does (`join_nil::VIEW`).
#[test]
#[ignore]
fn join_nil_renders() {
    let (emitted, errors) = join_nil::strict_app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// An app of one page, with no model.
fn page_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"page\", to: \"pages#show\"\n  resources :widgets, only: [:index]\n  resources :gadgets, only: [:index]\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show\n  end\nend\n")
        .write("app/views/pages/show.html.erb", "<p>hi</p>\n")
}

fn with_widget_model(app: emit_and_run::Overlay) -> emit_and_run::Overlay {
    app.write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
}

fn assert_probe_passes(app: emit_and_run::Overlay, probe: &str) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    run_probe(&emitted, probe);
}

fn run_probe(emitted: &Path, probe: &str) {
    std::fs::write(emitted.join("probe.py"), format!("{probe}\nprint(\"probe passed\")\n")).expect("write probe");
    let output = Command::new("python3").arg("probe.py").current_dir(emitted).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("probe passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1636: an Array query option renders as Rails 8.1.4 does, one
/// `key[]=value` pair per element and no query for an empty Array.
#[test]
#[ignore]
fn route_helper_array_query_option_renders() {
    let app = with_widget_model(page_app())
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show\n    @link = widgets_path(ids: [params[:a], params[:b]])\n    @paged = gadgets_path(ids: [params[:a]], page: params[:page])\n  end\nend\n")
        .write("app/views/pages/show.html.erb", "<p><%= @link %></p>\n");
    assert_probe_passes(app, r#"from app.v2.route_helpers import RouteHelpers
from app.v2 import dispatch

got = [
    RouteHelpers.widgets_path(["1", "2"]),
    RouteHelpers.widgets_path([1, 2]),
    RouteHelpers.widgets_path(["a b&"]),
    RouteHelpers.widgets_path([]),
    RouteHelpers.widgets_path(None),
    RouteHelpers.gadgets_path(["1"], "2"),
    RouteHelpers.gadgets_path([], "2"),
    dispatch.handle("GET", "/page", params={"a": "1", "b": "2"}).body.strip(),
]
want = [
    "/widgets?ids%5B%5D=1&ids%5B%5D=2",
    "/widgets?ids%5B%5D=1&ids%5B%5D=2",
    "/widgets?ids%5B%5D=a+b%26",
    "/widgets",
    "/widgets",
    "/gadgets?ids%5B%5D=1&page=2",
    "/gadgets?page=2",
    "<p>/widgets?ids%5B%5D=1&amp;ids%5B%5D=2</p>",
]
if got != want:
    raise AssertionError(f"{got!r}")
"#);
}

/// #1637: an app with no model ships every runtime module its files import.
#[test]
#[ignore]
fn app_without_models_serves_a_page() {
    assert_probe_passes(page_app(), r#"import app.schema_sql
from app import db
from app.test_support import TestClient

db.setup_test_db(app.schema_sql.CREATE_TABLES)
response = TestClient().get("/page")
if (response.status, response.body.strip()) != (200, "<p>hi</p>"):
    raise AssertionError(f"{response.status} {response.body!r}")
"#);
}

/// #1637: an app with no view imports, and its action answers.
#[test]
#[ignore]
fn app_without_views_serves_a_page() {
    let app = with_widget_model(page_app())
        .remove("app/views/pages/show.html.erb")
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show\n    render plain: \"hi\"\n  end\nend\n");
    assert_probe_passes(app, r#"from app.v2 import dispatch

response = dispatch.handle("GET", "/page")
if (response.status, response.body) != (200, "hi"):
    raise AssertionError(f"{response.status} {response.body!r}")
"#);
}

/// #1643: a Bool or nil turned into text is spelled as Ruby spells it.
#[test]
#[ignore]
fn bool_and_nil_to_s_are_spelled_as_ruby() {
    let app = with_widget_model(page_app())
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show\n    @links = [widgets_path(active: true), widgets_path(active: false), widgets_path(active: nil)]\n  end\nend\n")
        .write("app/views/pages/show.html.erb", "<p><%= @links.join(\" \") %> <%= true %> <%= nil %>.</p>\n")
        .write("app/models/widget.rb", r##"class Widget < ApplicationRecord
  def self.label(flag)
    "on: #{flag}"
  end

  def self.labels
    [label(true), label(false), label(nil), label(1), label("a"), nil.to_s, true.to_s, false.to_s]
  end

  def self.text(ruby_to_s)
    ruby_to_s.to_s
  end

  def self.joined
    [true, nil, 1, "a", false].join(",")
  end

  def self.starred
    [true, false] * "-"
  end

  def shown
    "name: #{name}."
  end

  def settled
    "#{id}/#{id.to_s}/#{"a".upcase}"
  end
end
"##);
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let models = std::fs::read_to_string(emitted.join("app/v2/models.py")).expect("models.py");
    let settled = models.split("def settled").nth(1).expect("settled").split("def ").next().unwrap();
    assert!(!settled.contains("ruby_to_s"), "{settled}");
    run_probe(&emitted, r#"from app.v2.models import Widget
from app.v2.route_helpers import RouteHelpers
from app.v2 import dispatch

got = [
    Widget.labels(),
    [Widget.text(True), Widget.text(False), Widget.text(None), Widget.text(7)],
    Widget.joined(),
    Widget.starred(),
    [Widget().shown(), Widget({"name": "w"}).shown()],
    Widget({"id": 7}).settled(),
    [RouteHelpers.widgets_path(active=v) for v in (True, False, None, "x", 1)],
    dispatch.handle("GET", "/page").body.strip(),
]
want = [
    ["on: true", "on: false", "on: ", "on: 1", "on: a", "", "true", "false"],
    ["true", "false", "", "7"],
    "true,,1,a,false",
    "true-false",
    ["name: .", "name: w."],
    "7/7/A",
    ["/widgets?active=true", "/widgets?active=false", "/widgets", "/widgets?active=x", "/widgets?active=1"],
    "<p>/widgets?active=true /widgets?active=false /widgets true .</p>",
]
if got != want:
    raise AssertionError(f"{got!r}")
"#);
}

/// #1644: a model's route helper calls answer as Rails 8.1.4's do.
#[test]
#[ignore]
fn model_calls_route_helpers() {
    let app = with_widget_model(page_app())
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: [:index, :show] do\n    resources :parts, only: [:show]\n  end\n  resources :gadgets, only: [:index, :show]\n  get \"docs\", to: \"pages#show\"\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"gadgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"parts\", force: :cascade do |t|\n    t.integer \"widget_id\"\n  end\nend\n")
        .write("app/models/widget.rb", r##"class Widget < ApplicationRecord
  include Rails.application.routes.url_helpers

  def link
    widgets_path(page: "2")
  end

  def me
    widget_path(self)
  end

  def tagged
    "go: #{widgets_path}"
  end

  def filtered(query)
    widgets_path(**query)
  end

  def docs_path
    "own"
  end

  def docs
    docs_path
  end
end
"##)
        .write("app/models/gadget.rb", "class Gadget < ApplicationRecord\n  include Rails.application.routes.url_helpers\n\n  def to_param\n    \"g-#{id}\"\n  end\n\n  def me\n    gadget_path(self)\n  end\nend\n")
        .write("app/models/part.rb", "class Part < ApplicationRecord\n  include Rails.application.routes.url_helpers\n  belongs_to :widget\n\n  def nested\n    widget_part_path(widget, self)\n  end\nend\n");
    assert_probe_passes(app, r#"import app.schema_sql
from app import db
from app.v2.models import Gadget, Part, Widget

db.setup_test_db(app.schema_sql.CREATE_TABLES)
widget = Widget.create_bang({"name": "w"})
part = Part.create_bang({"widget_id": widget.id})
got = [
    Widget().link(),
    widget.me(),
    widget.tagged(),
    widget.filtered({"page": "3"}),
    widget.docs(),
    Gadget({"id": 7}).me(),
    part.nested(),
]
want = ["/widgets?page=2", "/widgets/1", "go: /widgets", "/widgets?page=3", "own", "/gadgets/g-7", "/widgets/1/parts/1"]
if got != want:
    raise AssertionError(f"{got!r}")
"#);
}

/// #2074: a namespaced model does not replace the top-level one of its last segment.
#[test]
#[ignore]
fn namespaced_model_keeps_the_top_level_class() {
    let app = emit_and_run::real_blog()
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  validates :title, presence: true\n\n  def self.label\n    \"top\"\n  end\n")
        .edit("db/schema.rb", "  create_table \"comments\"", "  create_table \"admin_notes\", force: :cascade do |t|\n    t.integer \"article_id\", null: false\n    t.text \"body\"\n  end\n\n  create_table \"comments\"")
        .write("app/models/admin/base.rb", "module Admin\n  class Base < ApplicationRecord\n    self.abstract_class = true\n\n    def shared\n      \"shared\"\n    end\n  end\nend\n")
        .write("app/models/admin/note.rb", "module Admin\n  class Note < Base\n    self.table_name = \"admin_notes\"\n    belongs_to :article, class_name: \"Admin::Article\"\n  end\nend\n")
        .write("app/models/admin/article.rb", r#"module Admin
  class Article < ApplicationRecord
    self.table_name = "articles"
    has_many :notes, class_name: "Admin::Note", foreign_key: "article_id"

    def self.label
      "admin"
    end

    def self.labels
      [Article.label, ::Article.label, name]
    end
  end
end
"#)
        .write("app/views/articles/index.html.erb", "<p><%= Article.label %> <%= Admin::Article.label %> <%= Admin::Article.count %></p>\n");
    assert_probe_passes(app, r#"import app.schema_sql
from app import db
from app.v2 import dispatch, models
from app.v2.models import Admin_Article, Admin_Note, Article

db.setup_test_db(app.schema_sql.CREATE_TABLES)
made = Admin_Article.create_bang({"title": "t", "body": "a body long enough"})
note = Admin_Note.create_bang({"article_id": made.id, "body": "n"})
got = [
    Article.label(),
    Admin_Article.labels(),
    [type(made) is Admin_Article, type(Admin_Article.find(made.id)) is Admin_Article, type(Article.find(made.id)) is Article],
    [n.body for n in made.notes()],
    type(note.article()) is Admin_Article,
    note.shared(),
]
want = ["top", ["admin", "top", "Admin::Article"], [True, True, True], ["n"], True, "shared"]
if got != want:
    raise AssertionError(f"{got!r}")
body = dispatch.handle("GET", "/articles").body
if "<p>top admin 1</p>" not in body:
    raise AssertionError(body)
"#);
}

/// #2675: a write is committed as it runs, so the next server process reads it, and explicit transactions still roll back.
#[test]
#[ignore]
fn writes_survive_the_process() {
    let (emitted, errors) = emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    run_probe(&emitted, r#"import os, sqlite3, subprocess, sys

PATH = "storage/probe.sqlite3"
CHILD = """
import asyncio, sys
from app import db
from app.schema_sql import CREATE_TABLES
from app.v2 import dispatch
from app.v2.models import Article

db.open_production_db(sys.argv[1], CREATE_TABLES)
if sys.argv[2] == "write":
    made = dispatch.handle("POST", "/articles", params={"article[title]": "kept", "article[body]": "a body long enough"})
    assert made.status in (302, 303), made.status
    db.Db.exec("BEGIN")
    Article.create_bang({"title": "rolled back", "body": "a body long enough"})
    db.Db.exec("ROLLBACK")
    db.Db.exec("BEGIN")
    Article.create_bang({"title": "outer", "body": "a body long enough"})
    db.Db.exec("SAVEPOINT inner_one")
    Article.create_bang({"title": "inner", "body": "a body long enough"})
    db.Db.exec("ROLLBACK TO SAVEPOINT inner_one")
    db.Db.exec("RELEASE SAVEPOINT inner_one")
    db.Db.exec("COMMIT")
    assert not db.conn().in_transaction
print([a.title for a in Article.all()])
"""

def child(mode):
    out = subprocess.run([sys.executable, "-c", CHILD, PATH, mode], capture_output=True, text=True)
    if out.returncode != 0:
        raise AssertionError(out.stderr)
    return out.stdout.strip()

os.makedirs("storage", exist_ok=True)
got = [child("write"), child("read"), [r[0] for r in sqlite3.connect(PATH).execute("SELECT title FROM articles ORDER BY id")]]
want = ["['kept', 'outer']", "['kept', 'outer']", ["kept", "outer"]]
if got != want:
    raise AssertionError(f"{got!r}")
"#);
}

fn assert_page_test_passes(app: emit_and_run::Overlay) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3").args(["-m", "unittest", "tests.test_probes_controller"]).current_dir(&*emitted).output().expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1935: a local assigned in a condition is kept, tested as Ruby does and read after the `if` (`condition_assign`).
#[test]
#[ignore]
fn condition_assignments_render() {
    assert_page_test_passes(condition_assign::dynamic_app());
}

/// #1792: a `class:` Array with pieces known only at render time renders as Rails 8.1.4 does (`class_lists`).
#[test]
#[ignore]
fn class_lists_render() {
    assert_page_test_passes(class_lists::app());
}

/// #1681: an app helper called from a template and a layout renders as Rails
/// 8.1.4 does (`app_helpers_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_app_helpers_render() {
    let (emitted, errors) = app_helpers_app::app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("controller test");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1671: a record time's `iso8601`, bare, in the tag builder, in `time_tag`
/// and in a helper, is Rails' text (`record_time_iso8601_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_record_time_iso8601_renders() {
    let (emitted, errors) = record_time_iso8601_app::app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_articles_controller.py");
    let source = std::fs::read_to_string(&test).expect("controller test");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_articles_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python unittest");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 1 test"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #938: `&.` on a receiver that is no plain read, and a write through one, answer as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    for app in [safe_navigation_app::app(), safe_navigation_app::writes_app()] {
        let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Python);
        assert!(errors.is_empty(), "{errors:?}");
        let output = Command::new("python3")
            .args(["-m", "unittest", "tests.test_article"])
            .current_dir(&*emitted)
            .output()
            .expect("run python3");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success() && stderr.contains("Ran 2 tests"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
    }
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_article"])
        .current_dir(&*emitted)
        .output()
        .expect("run python3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 2 tests"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    let (emitted, errors) = module_methods_app::app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_article"])
        .current_dir(&*emitted)
        .output()
        .expect("run python3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 3 tests"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    let (emitted, errors) = own_to_param_app::app().emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("tests/test_probes_controller.py");
    let source = std::fs::read_to_string(&test).expect("test_probes_controller.py");
    std::fs::write(&test, source.replace(".include_p(", ".__contains__(")).expect("write probe");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_probes_controller", "tests.test_articles_controller", "tests.test_comments_controller"])
        .current_dir(&*emitted)
        .output()
        .expect("run python3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains("Ran 5 tests"), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Python);
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("python3")
        .args(["-m", "unittest", "tests.test_article"])
        .current_dir(&*emitted)
        .output()
        .expect("run python3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && stderr.contains(&format!("Ran {} tests", rows.len())), "{}\n{stderr}", String::from_utf8_lossy(&output.stdout));
}
