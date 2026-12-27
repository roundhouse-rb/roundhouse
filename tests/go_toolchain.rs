//! Go toolchain integration test — Phase 1 forcing function.
//!
//! Generates the emitted Go project for a fixture into a scratch dir
//! and runs `go vet ./app` against it. Go's `vet` parses + type-checks
//! the package without linking — closest equivalent to `cargo check` /
//! `crystal build --no-codegen` / `tsc --noEmit`.
//!
//! Scoped to the `./app` package, which as of Phase 4c contains
//! controllers, http runtime, and models all flat in one package.
//!
//! Marked `#[ignore]`; run with:
//!
//!     cargo test --test go_toolchain -- --ignored --nocapture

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
#[path = "support/format_constraint.rs"]
#[allow(dead_code)]
mod format_constraint;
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
#[path = "support/nilable_string_view.rs"]
#[allow(dead_code)]
mod nilable_string_view;
#[path = "support/go_nil_narrowed.rs"]
#[allow(dead_code)]
mod go_nil_narrowed;
#[path = "support/go_nil_literal_left.rs"]
#[allow(dead_code)]
mod go_nil_literal_left;
#[path = "support/each_receiver_once.rs"]
#[allow(dead_code)]
mod each_receiver_once;
#[path = "support/join_nil.rs"]
#[allow(dead_code)]
mod join_nil;
#[path = "support/go_view_predicate.rs"]
mod go_view_predicate;
#[path = "support/go_test_literal_receiver.rs"]
mod go_test_literal_receiver;
#[path = "support/go_action_controller_api.rs"]
mod go_action_controller_api;
#[path = "support/go_conditional_operand.rs"]
mod go_conditional_operand;
#[path = "support/go_namespaced_fixture.rs"]
mod go_namespaced_fixture;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;

use roundhouse::emit::go;
use roundhouse::ingest::ingest_app;

#[test]
fn real_blog_runtime_calls_use_qualified_class_names() {
    let mut app = ingest_app(roundhouse::fixtures::real_blog()).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = go::emit(&app);
    for (path, calls) in [
        ("app/v2/flash.go", vec!["NewActionDispatchFlashNow(self)", "NewActionDispatchFlash()"]),
        ("app/v2/router.go", vec!["return NewActionDispatchRouterMatchResult("]),
        ("app/v2/session.go", vec![
            "NewActionDispatchSession(self.ToH())",
            "NewActionDispatchSession()",
            "ActionDispatchSession_cookie_decode(fmt.Sprintf(\"%v\", parts[0]))",
            "ActionDispatchSession_cookie_decode(fmt.Sprintf(\"%v\", parts[1]))",
            "ActionDispatchSession_cookie_encode(k)",
            "ActionDispatchSession_cookie_encode(fmt.Sprintf(\"%v\", self.OpGet(k)))",
        ]),
    ] {
        let file = files.iter().find(|file| file.path == Path::new(path)).expect("runtime file");
        for call in calls {
            assert!(file.content.contains(call), "{path} must call {call}");
        }
    }
}

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-go-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = go::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

fn go_mod_tidy(scratch: &Path) {
    let tidy = Command::new("go")
        .arg("mod")
        .arg("tidy")
        .current_dir(scratch)
        .output()
        .expect("run go mod tidy");
    assert!(
        tidy.status.success(),
        "go mod tidy failed at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&tidy.stdout),
        String::from_utf8_lossy(&tidy.stderr),
    );
}

fn assert_go_passes(fixture: &str, scratch: &Path) {
    go_mod_tidy(scratch);
    let output = Command::new("go")
        .arg("vet")
        .arg("./app/v2/")
        .current_dir(scratch)
        .output()
        .expect("run go vet");

    assert!(
        output.status.success(),
        "go vet failed on emitted {fixture} project at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn real_blog_go_vet_passes() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-vet");
    generate_project(fixture, &scratch);
    assert_go_passes("real-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_go_test_passes() {
    // Phase 2 forcing function: emit real-blog and run `go test ./...`,
    // the same discovery the emitted README documents. Asserts zero
    // failures across the fixture, model, and controller tests.
    // `./app/v2/` alone would stay green if a later package grew tests.
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-test");
    generate_project(fixture, &scratch);
    go_mod_tidy(&scratch);

    let output = Command::new("go")
        .arg("test")
        .arg("./...")
        .current_dir(&scratch)
        .output()
        .expect("run go test");

    assert!(
        output.status.success(),
        "go test failed on emitted real-blog at {}:\n\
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
    // locale named in an error: Go has no Symbol apart from string, so `"de"` shows as `:de`.
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/i18n_probe_test.go"), r#"package v2

import (
	"reflect"
	"testing"
)

func TestI18nLocalesProbe(t *testing.T) {
	expect := func(what string, got, want interface{}) {
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("%s: %#v", what, got)
		}
	}
	expect("lookups", Article_lookups(), []string{"Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"})
	expect("polish", Article_polish(), []string{"1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"})
	expect("restored", I18n_locale(), "en")
	expect("named", []string{Article_named("pl"), Article_named("en"), Article_named(nil)}, []string{"Cześć", "Hello", "Hello"})
	expect("dynamic", []string{Article_probe_key("greet"), Article_only_key("xx")}, []string{"Hello", "Translation missing: en.probe.only_xx"})
	func() {
		defer func() {
			e, ok := recover().(*I18nInvalidLocale)
			if !ok {
				t.Fatalf("named de: %#v", e)
			}
			expect("named de", e.Message, ":de is not a valid locale")
		}()
		Article_named("de")
	}()
}
"#).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-run", "TestI18nLocalesProbe", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn real_blog_record_slice_runs() {
    // The answers `emit_and_run::record_slice` checks on CRuby.
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/record_slice_probe_test.go"), r#"package v2

import (
	"reflect"
	"testing"
)

func TestRecordSliceProbe(t *testing.T) {
	if got := Article_sliced(); !reflect.DeepEqual(got, []string{"2", "Sliced", "7", "1", "Other", "3", "Bound", "5", "4", "A comment body."}) {
		t.Fatalf("sliced: %#v", got)
	}
}
"#).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-run", "TestRecordSliceProbe", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn constructor_optionals_of_mixed_types_build_and_keep_their_defaults() {
    // The router's constructors have String optionals, then Integer ones;
    // an omitted `guard` is -1, no guard, not Go's zero.
    let (emitted, errors) = emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/ctor_optionals_test.go"), r#"package v2

import "testing"

func TestCtorOptionals(t *testing.T) {
	r := NewActionDispatchRouterRoute("GET", "/x", "XController", "show")
	if r.Guard != -1 || r.ReqFormat != "" {
		t.Fatalf("omitted: guard %d format %q", r.Guard, r.ReqFormat)
	}
	g := NewActionDispatchRouterRoute("GET", "/x", "XController", "show", "json", "", "", 3)
	if g.Guard != 3 || g.ReqFormat != "json" {
		t.Fatalf("passed: guard %d format %q", g.Guard, g.ReqFormat)
	}
	m := NewActionDispatchRouterMatchResult("C", "a", map[string]string{})
	if m.Index != 0 || m.Guard != -1 {
		t.Fatalf("result omitted: index %d guard %d", m.Index, m.Guard)
	}
	f := NewActionDispatchRouterMatchResult("C", "a", map[string]string{}, "json", int64(2), int64(5))
	if f.Index != 2 || f.Guard != 5 || f.ReqFormat != "json" {
		t.Fatalf("result passed: index %d guard %d format %q", f.Index, f.Guard, f.ReqFormat)
	}
	hit := ActionDispatchRouter_match("GET", "/x", []*ActionDispatchRouterRoute{r})
	if hit == nil || hit.Guard != -1 {
		t.Fatalf("a matched route with no guard: %#v", hit)
	}
	n := NewActionDispatchRouterMatchResult("C", "a", map[string]string{}, nil, 2, 5)
	if n.ReqFormat != "" || n.Index != 2 || n.Guard != 5 {
		t.Fatalf("an explicit nil and bare integers: format %q index %d guard %d", n.ReqFormat, n.Index, n.Guard)
	}
}
"#).expect("write probe");
    go_mod_tidy(&emitted);
    for args in [vec!["build", "./..."], vec!["test", "-count=1", "-run", "TestCtorOptionals", "./app/v2/"]] {
        let output = Command::new("go").args(&args).current_dir(&*emitted).output().expect("run go");
        assert!(
            output.status.success(),
            "go {args:?}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
#[ignore]
fn a_float_optional_of_mixed_types_takes_a_bare_integer() {
    // A bare integer literal boxes as Go's `int`.
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def scored(label = \"a\", ratio = 1.5, count = 7)\n    ratio\n  end\n\n  def scored_from_ruby\n    scored(\"x\", 2, 3)\n  end\n\n  def counted(label = \"a\", count = 7)\n    count\n  end\n\n  def counted_from_ruby\n    counted(\"x\", 3)\n  end\n\n  def counted_nil_label\n    counted(nil, 4)\n  end\n\n",
        )
        .write("sig/article_scored.rbs", "class Article\n  def scored: (?String label, ?Float ratio, ?Integer count) -> Float\n  def scored_from_ruby: () -> Float\n  def counted: (?String? label, ?Integer count) -> Integer\n  def counted_from_ruby: () -> Integer\n  def counted_nil_label: () -> Integer\nend\n")
        .emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/float_optional_test.go"), r#"package v2

import "testing"

func TestFloatOptional(t *testing.T) {
	a := &Article{}
	if got := a.Scored(); got != 1.5 {
		t.Fatalf("omitted: %v", got)
	}
	if got := a.Scored("x", 2.5); got != 2.5 {
		t.Fatalf("a float: %v", got)
	}
	if got := a.Scored("x", 2); got != 2.0 {
		t.Fatalf("a bare integer: %v", got)
	}
	if got := a.Scored("x", int64(3)); got != 3.0 {
		t.Fatalf("an int64: %v", got)
	}
	if got := a.ScoredFromRuby(); got != 2.0 {
		t.Fatalf("a float from a Ruby call: %v", got)
	}
	if got := a.CountedFromRuby(); got != 3 {
		t.Fatalf("an integer from a Ruby call: %v", got)
	}
	if got := a.CountedNilLabel(); got != 4 {
		t.Fatalf("a nil from a Ruby call: %v", got)
	}
}
"#).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-run", "TestFloatOptional", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn nilable_numeric_optionals_narrow_after_a_nil_guard() {
    // `return … if x.nil?` narrows with a plain assertion, so the boxed value must be the type it asserts.
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def nil_ratio(label = \"a\", ratio = 1)\n    return 0.5 if ratio.nil?\n    ratio + 1.5\n  end\n\n  def nil_count(label = \"a\", count = 2)\n    return 0 if count.nil?\n    count + 1\n  end\n\n  def ratio_from_ruby\n    nil_ratio(\"x\", 2)\n  end\n\n  def count_from_ruby\n    nil_count(\"x\", 3)\n  end\n\n",
        )
        .write("sig/article_nilable.rbs", "class Article\n  def nil_ratio: (?String label, ?Float? ratio) -> Float\n  def nil_count: (?String label, ?Integer? count) -> Integer\n  def ratio_from_ruby: () -> Float\n  def count_from_ruby: () -> Integer\nend\n")
        .emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/nilable_optional_test.go"), r#"package v2

import "testing"

func checkFloat(t *testing.T, name string, want float64, f func() float64) {
	defer func() {
		if r := recover(); r != nil {
			t.Errorf("%s: panic: %v", name, r)
		}
	}()
	if got := f(); got != want {
		t.Errorf("%s: %v (want %v)", name, got, want)
	}
}

func checkInt(t *testing.T, name string, want int64, f func() int64) {
	defer func() {
		if r := recover(); r != nil {
			t.Errorf("%s: panic: %v", name, r)
		}
	}()
	if got := f(); got != want {
		t.Errorf("%s: %v (want %v)", name, got, want)
	}
}

func TestNilableOptionals(t *testing.T) {
	a := &Article{}
	checkFloat(t, "float omitted", 2.5, func() float64 { return a.NilRatio() })
	checkFloat(t, "float nil", 0.5, func() float64 { return a.NilRatio("x", nil) })
	checkFloat(t, "float bare int", 3.5, func() float64 { return a.NilRatio("x", 2) })
	checkFloat(t, "float int64", 3.5, func() float64 { return a.NilRatio("x", int64(2)) })
	checkFloat(t, "float float", 4.0, func() float64 { return a.NilRatio("x", 2.5) })
	checkFloat(t, "float from ruby", 3.5, func() float64 { return a.RatioFromRuby() })
	checkInt(t, "int omitted", 3, func() int64 { return a.NilCount() })
	checkInt(t, "int nil", 0, func() int64 { return a.NilCount("x", nil) })
	checkInt(t, "int bare int", 4, func() int64 { return a.NilCount("x", 3) })
	checkInt(t, "int int64", 4, func() int64 { return a.NilCount("x", int64(3)) })
	checkInt(t, "int from ruby", 4, func() int64 { return a.CountFromRuby() })
}
"#).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-run", "TestNilableOptionals", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn real_blog_flash_each_yields() {
    // A yielding runtime method takes the block as a Go function.
    let (emitted, errors) = emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/flash_each_test.go"), r#"package v2

import (
	"reflect"
	"testing"
)

func TestFlashEachYieldsPopulatedFields(t *testing.T) {
	flash := NewActionDispatchFlash(map[string]string{"alert": "Oops"})
	var got []string
	flash.Each(func(k string, v string) { got = append(got, k+"="+v) })
	if !reflect.DeepEqual(got, []string{"alert=Oops"}) {
		t.Fatalf("%#v", got)
	}
}
"#).expect("write test");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-run", "TestFlashEachYieldsPopulatedFields", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// #1714: a model test calling `Article.create!` and `article.persisted?`.
fn bang_test_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write(
        "test/models/bang_test.rb",
        "require \"test_helper\"\n\nclass BangTest < ActiveSupport::TestCase\n  test \"create! saves a record\" do\n    article = Article.create!(title: \"Bang\", body: \"A body long enough to pass.\")\n    assert article.persisted?\n    assert_not article.new_record?\n    draft = Article.create(title: \"\", body: \"\")\n    assert_not draft.persisted?\n  end\nend\n",
    )
}

/// The Go test calls what the Go emit defines: a class method by its
/// model function (`Article_create_bang`, `Article_create`), a
/// predicate with `Pred` (`NewRecordPred()`), and a predicate the
/// runtime's `ActiveRecord::Base` reads straight off an ivar
/// (`persisted?`) by the field the library emit reads (`Persisted`).
#[test]
fn a_model_test_calls_bang_and_predicate_methods_by_their_go_names() {
    let (emitted, errors) = bang_test_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    let test = std::fs::read_to_string(emitted.join("app/v2/bang_test.go")).expect("bang_test.go");
    for want in ["Article_create_bang(map", "Article_create(map", ".Persisted)", ".NewRecordPred()"] {
        assert!(test.contains(want), "missing {want}:\n{test}");
    }
    assert!(!test.contains("!(map") && !test.contains("?()"), "{test}");
}

#[test]
#[ignore]
fn a_model_test_with_bang_and_predicate_calls_runs() {
    let (emitted, errors) = bang_test_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestCreateSavesARecord", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestCreateSavesARecord"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A model that defines `persisted?` itself: the library emit writes it as
/// `PersistedPred()`, and the test calls that, not the field.
fn persisted_override_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :body, presence: true, length: { minimum: 10 }\n",
            "  validates :body, presence: true, length: { minimum: 10 }\n\n  def persisted?\n    false\n  end\n",
        )
        .write(
            "test/models/persisted_override_test.rb",
            "require \"test_helper\"\n\nclass PersistedOverrideTest < ActiveSupport::TestCase\n  test \"the override answers\" do\n    article = Article.create!(title: \"Bang\", body: \"A body long enough to pass.\")\n    assert_not article.persisted?\n  end\nend\n",
        )
}

#[test]
fn a_model_test_calls_a_models_own_persisted_override() {
    let (emitted, errors) = persisted_override_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    let test = std::fs::read_to_string(emitted.join("app/v2/persisted_override_test.go")).expect("persisted_override_test.go");
    assert!(test.contains("article.PersistedPred()") && !test.contains("article.Persisted)"), "{test}");
}

#[test]
#[ignore]
fn a_model_test_with_a_persisted_override_runs() {
    let (emitted, errors) = persisted_override_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestTheOverrideAnswers", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestTheOverrideAnswers"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A non-block `content_tag` with options renders as Rails 8.1.4 does
/// (#1780): the app's integration test, run by `go test`. Go's
/// test emit has no `assert_includes`; the probe defines it.
#[test]
#[ignore]
fn content_tag_with_options_renders() {
    assert_content_tag_test_passes(content_tag_options::app(content_tag_options::VIEW));
}

/// #1771's `content_tag … do … end` with options alone: the view's options
/// Hash literal reaches `content_tag_html` as the `map[string]interface{}`
/// it takes, where it was a `map[string]string` that didn't compile.
#[test]
#[ignore]
fn content_tag_block_with_options_renders() {
    assert_content_tag_test_passes(content_tag_options::app_rendering(
        "<%= content_tag :div, class: \"x\" do %>b<% end %>\n",
        &["<div class=\"x\">b</div>"],
    ));
}

fn assert_content_tag_test_passes(app: emit_and_run::Overlay) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(
        emitted.join("app/v2/assert_includes_test.go"),
        "package v2\n\nimport \"strings\"\n\nfunc assert_includes(body string, want string) {\n\tif !strings.Contains(body, want) {\n\t\tpanic(\"missing \" + want + \" in \" + body)\n\t}\n}\n",
    )
    .expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestContentTagRenders", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestContentTagRenders"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1802: a view's call to a model's own predicate builds and renders.
#[test]
#[ignore]
fn a_views_model_predicate_call_runs() {
    let (emitted, errors) = go_view_predicate::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/assert_includes_test.go"), go_view_predicate::GO_ASSERT_INCLUDES).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestTheIndexRenders", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestTheIndexRenders"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A view's 0-arg reads of a model's own methods build and render: a
/// trivial `attr_accessor` reader, an `Article | nil` receiver, a
/// namespaced model, and a method whose omitted optional params take
/// their literal Ruby defaults.
#[test]
#[ignore]
fn a_views_model_method_shapes_run() {
    let (emitted, errors) = go_view_predicate::shapes_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/assert_includes_test.go"), go_view_predicate::GO_ASSERT_INCLUDES).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestTheIndexRenders", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestTheIndexRenders"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1803: an assertion on a method of a new record parses and runs.
#[test]
#[ignore]
fn an_assertion_on_a_new_records_method_runs() {
    let (emitted, errors) = go_test_literal_receiver::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestANewArticleIsRecentAndNotFeatured", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestANewArticleIsRecentAndNotFeatured"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1804: a controller under `ActionController::API` builds and answers.
#[test]
#[ignore]
fn an_api_controller_runs() {
    let (emitted, errors) = go_action_controller_api::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestAnAPIControllerAnswers", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestAnAPIControllerAnswers"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1804: tiny-api (`ApplicationController < ActionController::API`) on
/// Go. Nothing else builds it for Go. Its controllers embed the runtime's
/// controller base now; the package still has other gaps (a uuid key typed
/// as `int64`, `render json:` in a helper), so this pins only that
/// `ActionControllerAPI` is no longer named.
#[test]
#[ignore]
fn tiny_api_names_no_action_controller_api_type() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tiny-api");
    let scratch = scratch_dir("tiny-api");
    generate_project(&fixture, &scratch);
    go_mod_tidy(&scratch);
    let vet = Command::new("go").args(["vet", "./..."]).current_dir(&scratch).output().expect("run go vet");
    let stderr = String::from_utf8_lossy(&vet.stderr);
    assert!(!stderr.contains("ActionControllerAPI"), "{stderr}");
    let controller = std::fs::read_to_string(scratch.join("app/v2/application_controller.go")).unwrap();
    assert!(controller.contains("*ActionControllerBase"), "{controller}");
}

/// #1696: the issue's reduction parses: its conditional operand of `&&`
/// is a func literal, not an `if` in expression position.
#[test]
#[ignore]
fn a_conditional_operand_of_and_parses() {
    let (emitted, errors) = go_conditional_operand::issue_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("gofmt").args(["-e", "-l", "app/v2/article.go"]).current_dir(&*emitted).output().expect("run gofmt");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A conditional operand of `&&` runs, answering as Ruby does.
#[test]
#[ignore]
fn a_conditional_operand_of_and_runs() {
    let (emitted, errors) = go_conditional_operand::note_app()
        .remove("test/models/note_headline_test.rb")
        .emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/note_headline_probe_test.go"), go_conditional_operand::GO_PROBE).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestNoteHeadlineProbe", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestNoteHeadlineProbe"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A conditional of non-nil scalars on the left of `||` is its own value,
/// as in Ruby, where 0 and "" are truthy.
#[test]
#[ignore]
fn a_conditional_scalar_left_of_or_is_kept() {
    let (emitted, errors) = go_conditional_operand::or_app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/note_or_probe_test.go"), go_conditional_operand::GO_OR_PROBE).expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestNoteOrProbe", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestNoteOrProbe"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// `link_to_unless`'s block form with a name that is an expression, not a
/// call (`"a" + "b"`), in a block without a parameter and in one whose
/// parameter the block doesn't read: the no-link branch still evaluates
/// the name, and the generated view builds.
#[test]
#[ignore]
fn a_link_to_unless_block_over_an_expression_name_builds() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/views/articles/index.html.erb",
            "<% content_for :title, \"Articles\" %>\n",
            "<% content_for :title, \"Articles\" %>\n<% t = @articles.nil? %>\n<%= link_to_unless !t, \"a\" + \"b\", \"/x\" do %>none<% end %>\n<%= link_to_unless !t, \"c\" + \"d\", \"/x\" do |name| %>none<% end %>\n",
        )
        .emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("real-blog with link_to_unless blocks", &emitted);
}

/// #1862: `link_to_if` / `link_to_unless` evaluate the url when no link
/// is made, and the generated view still builds and renders as Rails
/// (`link_to_if_eval_order::STRICT_VIEW`): the app's integration test, run by `go test`.
#[test]
#[ignore]
fn link_to_if_evaluates_its_url_and_renders() {
    assert_content_tag_test_passes(content_tag_options::app_rendering(link_to_if_eval_order::STRICT_VIEW, link_to_if_eval_order::STRICT_RENDERS));
}

/// #1861: `simple_format` with `sanitize: false` renders as Rails 8.1.4
/// does, multibyte texts included (`simple_format::VIEW`): the app's integration test, run by `go test`.
#[test]
#[ignore]
fn simple_format_renders() {
    assert_content_tag_test_passes(content_tag_options::app_rendering(simple_format::VIEW, simple_format::RENDERS));
}

/// #1865: `link_to` with a url the template computes renders as Rails
/// 8.1.4 does (`link_to_computed_url::VIEW`).
#[test]
#[ignore]
fn link_to_computed_url_renders() {
    assert_content_tag_test_passes(content_tag_options::app_rendering(link_to_computed_url::VIEW, link_to_computed_url::RENDERS));
}

/// #1890: a record handed to a route helper inside an output
/// expression renders as Rails 8.1.4 does
/// (`nested_route_helper_record::VIEW`).
#[test]
#[ignore]
fn nested_route_helper_record_renders() {
    assert_content_tag_test_passes(nested_route_helper_record::strict_app().0);
}

/// A template local assigned from the ivar of its own name renders as
/// Rails 8.1.4 does (`ivar_named_local::VIEW`).
#[test]
#[ignore]
fn ivar_named_local_renders() {
    assert_content_tag_test_passes(ivar_named_local::strict_app());
}

/// #1909: a record as an `if` condition renders as Rails 8.1.4 does
/// (`record_if_condition::VIEW`).
#[test]
#[ignore]
fn record_if_condition_renders() {
    assert_content_tag_test_passes(record_if_condition::strict_app());
}

/// #1909: an assignment as the `if` condition, the record read in the
/// branch, renders as Rails 8.1.4 does (`record_if_condition::ASSIGN_VIEW`).
#[test]
#[ignore]
fn record_if_assignment_renders() {
    assert_content_tag_test_passes(record_if_condition::strict_assign_app());
}

/// #1898: a record in a local the template assigns, handed to
/// `link_to`'s url helper, renders as Rails 8.1.4 does
/// (`link_to_template_local::VIEW`).
#[test]
#[ignore]
fn link_to_template_local_renders() {
    assert_content_tag_test_passes(link_to_template_local::strict_app());
}

/// #1910: a block with no parameter renders as Rails 8.1.4 does
/// (`each_no_param::VIEW`).
#[test]
#[ignore]
fn each_no_param_renders() {
    assert_content_tag_test_passes(each_no_param::strict_app());
}

/// An empty `map` block maps each element to nil, as Rails 8.1.4
/// does (`each_no_param::EMPTY_MAP_VIEW`).
#[test]
#[ignore]
fn each_no_param_empty_map_renders() {
    assert_content_tag_test_passes(each_no_param::strict_empty_map_app());
}

/// #1910: a block whose only parameter is a rest (`|*args|`) is refused,
/// not emitted as a loop that binds nothing (`each_no_param::REST_VIEW`).
#[test]
fn each_no_param_rest_blocks_are_refused() {
    let (_emitted, errors) = each_no_param::strict_rest_app().emit(roundhouse::project::BuildTarget::Go);
    for method in ["each", "map"] {
        assert!(
            errors.iter().any(|e| e.contains(&format!("{method} not supported")) && e.contains("a block with only a rest")),
            "{method}: {errors:?}"
        );
    }
}

/// #1921: an `unless` with no `else` in a view renders as Rails 8.1.4
/// does (`view_unless_no_else::VIEW`).
#[test]
#[ignore]
fn view_unless_no_else_renders() {
    assert_content_tag_test_passes(view_unless_no_else::strict_app());
}

/// #1937: a view reading a nullable string column with `==`, `!=`,
/// `empty?` and `length` renders as Rails 8.1.4 does
/// (`nilable_string_view::VIEW`).
#[test]
#[ignore]
fn nilable_string_view_renders() {
    assert_content_tag_test_passes(nilable_string_view::strict_app());
}

/// #1937: `==` and `!=` on a nullable string column evaluate each
/// operand once, left then right, as Rails 8.1.4 does
/// (`nilable_string_view::EFFECT_VIEW`, title present).
#[test]
#[ignore]
fn nilable_string_view_effect_renders() {
    assert_content_tag_test_passes(nilable_string_view::strict_effect_app());
}

/// #1937: with the column nil, `==` and `!=` render as Rails 8.1.4
/// does (`nilable_string_view::NIL_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_renders() {
    assert_content_tag_test_passes(nilable_string_view::strict_nil_app());
}

/// #1937: the same operands with a nil title: the right operand still
/// runs, as in Rails 8.1.4 (`nilable_string_view::EFFECT_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_effect_renders() {
    assert_content_tag_test_passes(nilable_string_view::strict_nil_effect_app());
}

/// #1946: `each` runs a receiver with an effect once, as Rails 8.1.4
/// does (`each_receiver_once::VIEW`).
#[test]
#[ignore]
fn each_receiver_once_renders() {
    assert_content_tag_test_passes(each_receiver_once::strict_app());
}

/// #1949: `join` reads a nil element as an empty string, as Rails 8.1.4
/// does (`join_nil::GO_VIEW`).
#[test]
#[ignore]
fn join_nil_renders() {
    assert_content_tag_test_passes(join_nil::strict_go_app());
}

/// #1949: a nil column beside an Integer joins as an empty string, as
/// Rails 8.1.4 does (`join_nil::MIXED_VIEW`).
#[test]
#[ignore]
fn join_nil_mixed_nil_renders() {
    assert_content_tag_test_passes(join_nil::strict_mixed_nil_app());
}

/// #1949: a present column beside an Integer joins as its text, as
/// Rails 8.1.4 does (`join_nil::MIXED_VIEW`).
#[test]
#[ignore]
fn join_nil_mixed_renders() {
    assert_content_tag_test_passes(join_nil::strict_mixed_app());
}

/// #1977: a String on the left of a nil column renders as Rails 8.1.4
/// does (`go_nil_literal_left::VIEW`).
#[test]
#[ignore]
fn go_nil_literal_left_nil_renders() {
    assert_content_tag_test_passes(go_nil_literal_left::strict_nil_app());
}

/// #1977: a String on the left of a present column renders as Rails
/// 8.1.4 does (`go_nil_literal_left::VIEW`).
#[test]
#[ignore]
fn go_nil_literal_left_renders() {
    assert_content_tag_test_passes(go_nil_literal_left::strict_app());
}

/// A nullable column compared after a nil check, on either side, renders as
/// Rails 8.1.4 does (`go_nil_narrowed::VIEW`).
#[test]
#[ignore]
fn go_nil_narrowed_renders() {
    assert_content_tag_test_passes(go_nil_narrowed::strict_app());
}

/// The nil check and the comparison in a controller and a model method,
/// where a local's reader narrows, render as Rails 8.1.4 does.
#[test]
#[ignore]
fn go_nil_narrowed_code_renders() {
    assert_content_tag_test_passes(go_nil_narrowed::strict_code_app());
}

/// Two nullable columns compare as Rails 8.1.4 does: nil equals only nil.
#[test]
#[ignore]
fn go_nil_column_pairs_render() {
    for app in go_nil_narrowed::strict_pair_apps() {
        assert_content_tag_test_passes(app);
    }
}

/// `join` runs a receiver with an effect once, as Rails 8.1.4 does
/// (`each_receiver_once::JOIN_VIEW`).
#[test]
#[ignore]
fn join_receiver_once_renders() {
    assert_content_tag_test_passes(each_receiver_once::strict_join_app());
}

/// #1820: a namespaced model's fixture file (`test/fixtures/admin/notes.yml`)
/// passes the issue's `go vet ./app/v2/` and loads, and the model test that
/// reads it back passes.
#[test]
#[ignore]
fn a_namespaced_models_fixture_loads() {
    let (emitted, errors) = go_namespaced_fixture::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("real-blog with namespaced fixtures", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestTheNamespacedFixtureLoads", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestTheNamespacedFixtureLoads"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

fn assert_probe_passes(app: emit_and_run::Overlay, name: &str, probe: &str) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/probe_test.go"), probe).expect("write probe");
    assert_go_passes(name, &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains(&format!("--- PASS: {name}")), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
#[ignore]
fn a_nullable_datetime_column_builds_and_keeps_null() {
    let app = emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.datetime \"published_at\"\n")
        .edit("test/fixtures/articles.yml", "one:\n", "one:\n  published_at: 2024-05-15 21:14:56\n")
        .edit("app/views/articles/_article.json.jbuilder", ":body,", ":body, :published_at,")
        .edit("app/views/articles/_form.html.erb", "  <div class=\"inline\">", "  <%= form.datetime_local_field :published_at %>\n  <div class=\"inline\">")
        .edit(
            "app/views/articles/show.html.erb",
            "<div id=\"comments\"",
            "<p>AT[<%= @article.published_at %>]<%= @article.published_state %>/<%= @article.published_flag %></p>\n<div id=\"comments\"",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            r#"  validates :title, presence: true

  def published_state
    published_at.nil? ? "draft" : "live"
  end

  def published_flag
    if published_at
      "yes"
    else
      "no"
    end
  end

  def unpublish
    self.published_at = nil
    save
  end
"#,
        )
        .write(
            "test/models/article_published_test.rb",
            r#"require "test_helper"

class ArticlePublishedTest < ActiveSupport::TestCase
  test "reads the datetime a fixture stores" do
    article = articles(:one)
    assert_not_nil article.published_at
    published = article.published_at
    assert_not_nil published
    assert_equal "live", article.published_state
  end

  test "keeps an unset datetime nil" do
    article = articles(:two)
    assert_nil article.published_at
    published = article.published_at
    assert_nil published
    assert_equal "draft", article.published_state
  end
end
"#,
        );
    assert_probe_passes(app, "TestNullableDatetime", r#"package v2

import (
	"fmt"
	"strings"
	"testing"
	"time"
)

func TestNullableDatetime(t *testing.T) {
	setupTest()
	stored := func(a *Article) string {
		stmt := Db_prepare(fmt.Sprintf("SELECT published_at FROM articles WHERE id = %d", a.ID))
		defer Db_finalize(stmt)
		Db_step_pred(stmt)
		if text := Db_column_text_opt(stmt, 0); text != nil {
			return *text
		}
		return "NULL"
	}
	create := func(attrs map[string]interface{}) *Article {
		attrs["title"] = "T"
		attrs["body"] = "Valid body content here."
		a := NewArticle(attrs)
		if !a.Save() {
			t.Fatal("not saved")
		}
		return a
	}
	check := func(got, want string) {
		t.Helper()
		if got != want {
			t.Errorf("got %q, want %q", got, want)
		}
	}
	unset := create(map[string]interface{}{})
	check(stored(unset), "NULL")
	for value, want := range map[string]string{
		"2024-05-15 21:14:56": "2024-05-15 21:14:56 UTC",
		"2024-05-15T21:14":    "2024-05-15 21:14:00 UTC",
		"2024-05-15":          "2024-05-15 00:00:00 UTC",
		"":                    "",
		"nope":                "",
	} {
		a := create(map[string]interface{}{"published_at": value})
		check(RhTimeToS(Article_find(a.ID).PublishedAt()), want)
		if want == "" {
			check(stored(a), "NULL")
		}
	}
	a := create(map[string]interface{}{"published_at": time.Date(2024, 5, 15, 21, 14, 56, 0, time.UTC)})
	show := func(a *Article) string {
		html := ViewsArticles_show(a)
		return html[strings.Index(html, "AT["):strings.Index(html, "</p>\n<div id=\"comments\"")]
	}
	check(show(a), "AT[2024-05-15 21:14:56 UTC]live/yes")
	check(show(unset), "AT[]draft/no")
	if json := ViewsArticles_article_json(a); !strings.Contains(json, `"published_at":"2024-05-15T21:14:56.000Z"`) {
		t.Error(json)
	}
	if json := ViewsArticles_article_json(unset); !strings.Contains(json, `"published_at":null`) {
		t.Error(json)
	}
	if v := unset.SerializableHash()["published_at"]; v != nil {
		t.Errorf("%v", v)
	}
	a.Update(map[string]interface{}{"published_at": nil})
	check(stored(a), "NULL")
	a.Update(map[string]interface{}{"published_at": "2024-01-02 03:04:05"})
	check(RhTimeToS(Article_find(a.ID).PublishedAt()), "2024-01-02 03:04:05 UTC")
	a.Unpublish()
	check(stored(a), "NULL")
}
"#);
}

#[test]
#[ignore]
fn a_nullable_column_in_a_case_builds() {
    let app = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"users\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"type\"\n    t.integer \"age\"\n    t.float \"score\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/admin.rb", "class Admin < User\nend\n")
        .write(
            "app/models/user.rb",
            r#"class User < ApplicationRecord
  def short_name?
    name.nil? || name.length < 3
  end

  def role
    case name
    when "root" then "R"
    when "" then "E"
    else "O"
    end
  end

  def ager
    case age
    when 0 then "zero"
    when 7 then "seven"
    else "other"
    end
  end

  def scored
    case score
    when 0 then "none"
    when 1.5 then "some"
    else "more"
    end
  end

  def kind
    case type
    when nil then "none"
    when "Admin" then "adm"
    else "?"
    end
  end
end
"#,
        );
    assert_probe_passes(app, "TestNullableCase", r#"package v2

import "testing"

func TestNullableCase(t *testing.T) {
	setupTest()
	for _, c := range []struct {
		attrs map[string]interface{}
		want  string
		short bool
	}{
		{map[string]interface{}{}, "user O other none", true},
		{map[string]interface{}{"type": "Admin", "name": "Al"}, "admin O other adm", true},
		{map[string]interface{}{"name": "", "age": int64(0)}, "user E zero none", true},
		{map[string]interface{}{"name": "root", "age": int64(7)}, "user R seven none", false},
	} {
		u := NewUser(c.attrs)
		got := u.DomPrefix() + " " + u.Role() + " " + u.Ager() + " " + u.Kind()
		if got != c.want || u.ShortNamePred() != c.short {
			t.Errorf("%v: got %q %v, want %q %v", c.attrs, got, u.ShortNamePred(), c.want, c.short)
		}
	}
	for score, want := range map[float64]string{0: "none", 1.5: "some", 2: "more"} {
		if got := NewUser(map[string]interface{}{"score": score}).Scored(); got != want {
			t.Errorf("score %v: got %q, want %q", score, got, want)
		}
	}
}
"#);
}

#[test]
#[ignore]
fn or_keeps_a_zero_or_empty_left() {
    let app = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"notes\", force: :cascade do |t|\n    t.string \"name\", null: false\n    t.string \"nick\"\n    t.integer \"qty\", null: false, default: 0\n    t.boolean \"on\"\n  end\n\n  create_table \"articles\"",
        )
        .write(
            "app/models/note.rb",
            r##"class Note < ApplicationRecord
  def bump
    @bumped = "ran"
    "fb"
  end

  def zero_or
    x = name.length - name.length
    x || 42
  end

  def kept_runs_nothing
    x = name.length
    y = x || bump.length
    "#{y}#{@bumped}"
  end

  def empty_or
    x = name[0, 0].to_s
    x || "fallback"
  end

  def past_end_or
    name[9] || "z"
  end

  def float_or
    x = 0.0
    x || 1.5
  end

  def qty_or
    qty || 9
  end

  def unread_fallback
    other = 5
    qty || other
  end

  def nick_or
    nick || bump
  end

  def on_or
    on || "off"
  end

  def hash_or
    h = { "a" => 0, "b" => 2 }
    "#{h["a"] || 42} #{h["z"] || 42}"
  end

  def text_or
    h = { "a" => "", "b" => "x" }
    "[#{h["a"] || "none"}] [#{h["z"] || "none"}]"
  end

  def flag_or
    h = { "a" => false, "b" => true }
    h["a"] || true
  end

  def array_or
    a = [0, 5]
    "#{a[0] || 42} #{a[9] || 42} #{a[-1] || 42}"
  end

  def maybe_or
    x = name.length > 2 ? 0 : nil
    x || 42
  end
end
"##,
        );
    assert_probe_passes(app, "TestOrKeepsZero", r#"package v2

import (
	"fmt"
	"testing"
)

func TestOrKeepsZero(t *testing.T) {
	check := func(name string, got, want interface{}) {
		if got != want {
			t.Errorf("%s: got %#v, want %#v", name, got, want)
		}
	}
	n := &Note{Name: "Hi"}
	check("zero", n.ZeroOr(), int64(0))
	check("empty", n.EmptyOr(), "")
	check("past the end", n.PastEndOr(), "z")
	check("float", n.FloatOr(), 0.0)
	check("qty", n.QtyOr(), int64(0))
	check("unread", n.UnreadFallback(), int64(0))
	check("on", n.OnOr(), "off")
	check("hash", n.HashOr(), "0 42")
	check("text", n.TextOr(), "[] [none]")
	check("flag", n.FlagOr(), true)
	check("array", n.ArrayOr(), "0 42 5")
	check("maybe nil", n.MaybeOr(), int64(42))
	check("maybe 0", (&Note{Name: "Hiya"}).MaybeOr(), int64(0))
	n.KeptRunsNothing()
	check("kept", fmt.Sprint(n.Bumped), fmt.Sprint((&Note{}).Bumped))
	n.Nick = OptString("")
	check("nick", n.NickOr(), "")
	check("kept", fmt.Sprint(n.Bumped), fmt.Sprint((&Note{}).Bumped))
	n.Nick = nil
	check("no nick", n.NickOr(), "fb")
	check("ran", fmt.Sprint(n.Bumped), "ran")
}
"#);
}

#[test]
fn or_on_a_string_that_may_be_nil_is_reported() {
    let reports = |body: &str| {
        let model = format!("class Note < ApplicationRecord\n  def label\n    {body}\n  end\nend\n");
        let schema = "ActiveRecord::Schema.define do\n  create_table \"notes\" do |t|\n    t.string \"name\", null: false\n  end\nend\n";
        let tree = [("db/schema.rb", schema), ("app/models/note.rb", &model)].map(|(p, s)| (p.into(), s.as_bytes().to_vec()));
        let mut app = roundhouse::ingest::ingest_app_from_tree(tree.into_iter().collect()).expect("ingest");
        roundhouse::session::analyze_and_lower(&mut app);
        let (_, diagnostics) = roundhouse::emit::diagnostics::scope(|| go::emit(&app));
        diagnostics.iter().filter(|d| d.message.contains("`||` on a String")).count()
    };
    assert_eq!(reports("x = name.length > 2 ? \"\" : nil\n    x || \"none\""), 1);
    assert_eq!(reports("name || \"none\""), 0);
}

#[test]
#[ignore]
fn an_omitted_param_takes_its_computed_default() {
    let app = emit_and_run::real_blog()
        .edit(
            "app/views/articles/index.html.erb",
            "<% content_for :title, \"Articles\" %>\n",
            "<% content_for :title, \"Articles\" %>\n<% @articles.each do |a| %><p>C:<%= a.tagline_c %>;<%= a.tagline_c(\"z\") %>;<%= a.reads_const %>;<%= a.lim %>;<%= a.titled %>;<%= a.meth %>;<%= a.pair %>;<%= a.pair(\"q\") %>;<%= a.kw %>;<%= a.long %>;<%= a.rate %>;<%= Article.cm %></p><% end %>\n",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            r##"  PREFIX = "c"
  LIMIT = 5
  RATE = 1.5
  LONG = "#{PREFIX}x".freeze

  validates :title, presence: true

  def tagline_c(prefix = PREFIX)
    "#{prefix}-t"
  end

  def reads_const
    "#{PREFIX}-#{LIMIT}"
  end

  def lim(n = LIMIT)
    "#{n}"
  end

  def titled(t = title)
    "#{t}!"
  end

  def meth(t = tagline_c)
    "#{t}?"
  end

  def pair(a = PREFIX, b = "#{a}!")
    "#{a}#{b}"
  end

  def kw(prefix: PREFIX, n: LIMIT)
    "#{prefix}#{n}"
  end

  def long(t = LONG)
    "#{t}"
  end

  def rate(t = RATE)
    "#{t}"
  end

  def self.cm(p = PREFIX)
    "#{p}="
  end
"##,
        );
    assert_probe_passes(app, "TestComputedDefaults", r#"package v2

import (
	"strings"
	"testing"
)

func TestComputedDefaults(t *testing.T) {
	setupTest()
	a := NewArticle(map[string]interface{}{"title": "T", "body": "Valid body content here."})
	want := "C:c-t;z-t;c-5;5;T!;c-t?;cc!;qq!;c5;cx;1.5;c="
	if html := ViewsArticles_index([]*Article{a}); !strings.Contains(html, "<p>"+want+"</p>") {
		t.Errorf("no %q in %s", want, html)
	}
}
"#);
}

/// #1935: a local assigned in a condition is kept, tested as Ruby does and read after the `if` (`condition_assign`).
#[test]
#[ignore]
fn condition_assignments_render() {
    assert_content_tag_test_passes(condition_assign::app(condition_assign::RECORD_VIEW, condition_assign::RECORD_RENDERS));
}

/// #1792: a `class:` Array with pieces known only at render time renders as Rails 8.1.4 does (`class_lists`).
#[test]
#[ignore]
fn class_lists_render() {
    assert_content_tag_test_passes(class_lists::app());
}

/// #1702: the server hands the router the whole path and the route table its constraints (`format_constraint::ANSWERS`).
#[test]
#[ignore]
fn a_format_constraint_refuses_json() {
    let (emitted, errors) = format_constraint::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    let cases: String = format_constraint::ANSWERS.iter().map(|(path, status, body)| format!("\t\t{{{path:?}, {status}, {body:?}}},\n")).collect();
    std::fs::write(
        emitted.join("app/v2/format_constraint_test.go"),
        format!(
            "package v2\n\nimport (\n\t\"net/http/httptest\"\n\t\"strings\"\n\t\"testing\"\n)\n\nfunc TestFormatConstraint(t *testing.T) {{\n\tSetupTestDB(CreateTables)\n\tfor _, c := range []struct {{\n\t\tpath   string\n\t\tstatus int\n\t\tbody   string\n\t}}{{\n{cases}\t}} {{\n\t\tw := httptest.NewRecorder()\n\t\tRouter().ServeHTTP(w, httptest.NewRequest(\"GET\", c.path, nil))\n\t\tif w.Code != c.status || !strings.Contains(w.Body.String(), c.body) {{\n\t\t\tt.Errorf(\"%s: %d %s\", c.path, w.Code, w.Body.String())\n\t\t}}\n\t}}\n}}\n"
        ),
    )
    .expect("write probe");
    go_mod_tidy(&emitted);
    let output = Command::new("go").args(["test", "-count=1", "-v", "-run", "TestFormatConstraint", "./app/v2/"]).current_dir(&*emitted).output().expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("--- PASS: TestFormatConstraint"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1681: an app helper called from a template and a layout renders as Rails
/// 8.1.4 does (`app_helpers_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_app_helpers_render() {
    assert_content_tag_test_passes(app_helpers_app::app());
}

/// #1671: a record time's `iso8601`, bare, in the tag builder, in `time_tag`
/// and in a helper, is Rails' text (`record_time_iso8601_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_record_time_iso8601_renders() {
    assert_content_tag_test_passes(record_time_iso8601_app::app());
}

/// #938: `&.` on a receiver that is no plain read answers as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    let (emitted, errors) = safe_navigation_app::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("safe navigation", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "SafeNavigation", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = stdout.matches("--- PASS: ").count();
    assert!(output.status.success() && passed == 2, "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("Active Storage tables", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "ActiveStorage", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = stdout.matches("--- PASS: ").count();
    assert!(output.status.success() && passed == 2, "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    let (emitted, errors) = module_methods_app::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("module methods", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "Module", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = stdout.matches("--- PASS: ").count();
    assert!(output.status.success() && passed == 3, "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    let (emitted, errors) = own_to_param_app::app().emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("app/v2/assert_includes_test.go"), go_view_predicate::GO_ASSERT_INCLUDES).expect("write probe");
    assert_go_passes("own to_param", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "ToParam", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = stdout.matches("--- PASS: ").count();
    assert!(output.status.success() && passed == 5, "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Go);
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:?}");
    assert_go_passes("core calls", &emitted);
    let output = Command::new("go")
        .args(["test", "-count=1", "-v", "-run", "TestCoreCalls", "./app/v2/"])
        .current_dir(&*emitted)
        .output()
        .expect("run go test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed = stdout.matches("--- PASS: ").count();
    assert!(output.status.success() && passed == rows.len(), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}
