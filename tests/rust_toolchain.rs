//! Rust toolchain integration test — the Phase 1 forcing function.
//!
//! Generates the emitted Rust project for a fixture into a scratch
//! directory and runs `cargo check` against it. "Zero errors" means
//! the emitter's output is syntactically valid Rust that the compiler
//! accepts at the structural level — not yet that it runs, just that
//! it compiles.
//!
//! Scoped to `tiny-blog` for Phase 1. Controllers are emitted as files
//! but not declared in `src/lib.rs` (they reference runtime the
//! generated code doesn't have yet). When Phase 2 lands, the scope
//! extends to real-blog + `cargo test` on the model tests.
//!
//! Marked `#[ignore]` so the default `cargo test` run stays fast —
//! this test shells out to cargo itself and is slow (multi-second) on
//! a cold scratch dir. Run explicitly with:
//!
//!     cargo test --test rust_toolchain -- --ignored --nocapture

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
#[path = "support/value_slots_app.rs"]
mod value_slots_app;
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
#[path = "support/nilable_string_view.rs"]
#[allow(dead_code)]
mod nilable_string_view;
#[path = "support/rust_bare_model.rs"]
mod rust_bare_model;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;

use roundhouse::emit::rust;
use roundhouse::ingest::ingest_app;

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-rust-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    // Emit from the post-analyze lowered IR, as `roundhouse --target rust` does
    roundhouse::session::analyze_and_lower(&mut app);
    let files = rust::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

// `tiny_blog_cargo_check_passes` retired in Phase 7.3 (2026-05-20).
// The legacy rust emit path it exercised is gone; rust doesn't
// yet cover tiny-blog's specific shape (Importmap LC absent,
// no `<Resource>Params` synthesis, `self.params["id"]` Value→i64
// coerce miss, `Posts::show` view-method-missing). When rust
// closes those gaps, a fresh tiny-blog smoke test can re-land
// against the rust path. Until then, `real_blog_cargo_test_passes`
// + `scripts/compare rust` carry the authoritative coverage.

/// The emitted Rust must retain the Rails instance-method shape for both
/// ActionController::Base defaults and a concrete real-blog controller.
#[test]
fn real_blog_controller_identity_methods_emit_as_instance_methods() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-controller-identity-emission");
    generate_project(fixture, &scratch);

    for (path, class_name) in [
        (scratch.join("src/action_controller_base.rs"), "ActionController::Base"),
        (scratch.join("src/controllers/articles_controller.rs"), "ArticlesController"),
    ] {
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        for method in ["controller_name", "controller_path"] {
            let signature = format!("pub fn {method}(&self) -> String");
            assert!(
                source.contains(&signature),
                "{class_name} should emit instance method `{signature}`:\n{source}"
            );
        }
    }
}

/// Execute the generated identity methods in the native Rust toolchain lane.
///
/// Kept ignored for the default suite because it shells out to Cargo; CI selects
/// this focused regression from the Rust compare job. The full-app cargo test
/// below remains a separate, broader local gate.
#[test]
#[ignore]
fn real_blog_controller_identity_values_match_rails() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-controller-identity-values");
    generate_project(fixture, &scratch);

    std::fs::create_dir_all(scratch.join("tests")).unwrap();
    std::fs::write(
        scratch.join("tests/controller_identity.rs"),
        r#"
use app::action_controller_base::Base;
use app::controllers::ArticlesController;

/// Verifies the generated controllers return their concrete Rails identities.
#[test]
fn controller_identity_values_match_rails() {
    let base = Base::default();
    assert_eq!(base.controller_name(), "base");
    assert_eq!(base.controller_path(), "action_controller/base");

    let controller = ArticlesController::default();
    assert_eq!(controller.controller_name(), "articles");
    assert_eq!(controller.controller_path(), "articles");
}
"#,
    )
    .unwrap();

    let output = Command::new("cargo")
        .args([
            "test",
            "--test",
            "controller_identity",
            "--",
            "--exact",
            "controller_identity_values_match_rails",
        ])
        .current_dir(&scratch)
        .output()
        .expect("run focused cargo test");

    assert!(
        output.status.success(),
        "focused cargo test failed on emitted real-blog project at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("test controller_identity_values_match_rails ... ok"),
        "the emitted controller identity value test did not run:\n{stdout}"
    );
}

/// Compile the complete generated application and execute its model/runtime
/// contracts with the actual Cargo dependency graph and packaged imports.
#[test]
#[ignore]
fn real_blog_cargo_test_passes() {
    // Phase 2b forcing function: emit real-blog, run cargo test
    // against the generated project, assert the non-ignored model
    // tests pass. Two tests are marked #[ignore] because they need
    // persistence runtime (Phase 3); the rest should pass cleanly.
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog");
    generate_project(fixture, &scratch);
    // Pin the shared Inflector's new String seam on the live backend,
    // not the legacy emit_method extraction walker.
    std::fs::create_dir_all(scratch.join("tests")).unwrap();
    std::fs::write(
        scratch.join("tests/formatted_pluralize.rs"),
        r#"
use app::inflector::Inflector;
#[test]
fn formatted_count_labels() {
    for (count, expected) in [
        ("1", "1 word"), ("1.0", "1.0 word"), ("1.00", "1.00 word"),
        ("01", "01 words"), ("1.", "1. words"), ("10.", "10. words"),
        ("10.0", "10.0 words"), ("1.01", "1.01 words"),
        ("1.0002", "1.0002 words"), ("1,001", "1,001 words"), ("", " words"),
        ("2\n1.0\n", "2\n1.0\n word"), ("1\r\n", "1\r\n words"),
        ("1.٠", "1.٠ words"),
    ] {
        assert_eq!(Inflector::pluralize_formatted(count, "word"), expected);
    }
}
"#,
    )
    .unwrap();
    // `i += 1` loop counters in transpiled runtime bodies: the rust
    // emitter used to drop the `+=` statement, so `enum_label` spun
    // forever on any value past the first label. A hang here is the
    // regression.
    std::fs::write(
        scratch.join("tests/op_assign_counter.rs"),
        r#"
use app::active_record_base::ActiveRecord;
#[test]
fn enum_label_walks_past_the_first_label() {
    let labels = vec!["draft".to_string(), "published".to_string(), "archived".to_string()];
    assert_eq!(ActiveRecord::enum_label(2, labels.clone(), vec![0, 1, 2]), Some("archived".to_string()));
    assert_eq!(ActiveRecord::enum_label(7, labels, vec![0, 1, 2]), None);
}
"#,
    )
    .unwrap();

    // Exercise complete runtime packaging and typed byte reads through the
    // generated Cargo project, including the real shared error implementation.
    std::fs::write(
        scratch.join("tests/route_path_captures.rs"),
        r#"
use app::errors_ext::Raised;
use app::router::Router;
#[test]
fn routed_captures_and_checked_bytes() {
    for (input, expected) in [("abc", "abc"), ("+%2B", "++"), ("%00", "\0"), ("%2500", "%00"), ("%C3%A9", "é")] {
        let path = format!("/echo/{input}");
        let hit = Router::match_pattern("/echo/:value", &path, "", "").expect("route");
        assert_eq!(hit["value"], expected);
    }
    assert_eq!(Router::capture_byte(vec![0, 255], 0), 0);
    assert_eq!(Router::capture_byte(vec![0, 255], 1), 255);
    for index in [-1, 1] {
        let error = std::panic::catch_unwind(|| Router::capture_byte(vec![0], index)).expect_err("invalid offset must reject");
        assert_eq!(error.downcast_ref::<Raised>().map(|e| (e.class, e.message.as_str())), Some(("ArgumentError", "Invalid encoding for path parameter")));
    }
    let error = std::panic::catch_unwind(|| Router::decode_capture("%FF")).expect_err("invalid UTF-8 must reject");
    assert_eq!(error.downcast_ref::<Raised>().map(|e| (e.class, e.message.as_str())), Some(("ArgumentError", "Invalid encoding for path parameter")));
}
"#,
    ).unwrap();

    let output = Command::new("cargo")
        .arg("test")
        .arg("--quiet")
        .current_dir(&scratch)
        .output()
        .expect("run cargo test");

    assert!(
        output.status.success(),
        "cargo test failed on emitted real-blog project at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Query-count regression gate for the `includes(:comments)` eager-load
/// (roundhouse#40, #27).
///
/// `compare` and the emitted controller tests assert byte-identical
/// HTML, and are *structurally blind* to this N+1: eager-load and 1+N
/// render the same bytes — only the query strategy differs. So a query
/// counter is the only instrument that catches a regression. This was a
/// real, silent bug: rust cloned the `iter_mut()` receiver of the
/// `_preload_comments` distribute loop, so the writes hit a throwaway
/// temporary and `/articles` ran 1+N instead of 2 — undetectable by
/// every existing gate.
///
/// Mirrors spinel's `runtime/spinel/test/query_count_test.rb`. Emits
/// real-blog, injects a `tests/` integration test into the generated
/// crate that drives `GET /articles` through `axum-test` and reads the
/// SQL the new `Db::capture_sql_*` thread-local funnel recorded, then
/// runs it with `cargo test`. Asserts exactly 2 queries (parent SELECT
/// + one batched comments preload) and no per-article `WHERE article_id
/// = N` lazy filter.
///
/// `#[ignore]` like its siblings — shells out to cargo, slow on a cold
/// scratch dir. Run with:
///
///     cargo test --test rust_toolchain -- --ignored --nocapture
#[test]
#[ignore]
fn real_blog_articles_index_is_two_queries() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-query-count");
    generate_project(fixture, &scratch);

    // Integration test injected into the generated crate. Lives in
    // `tests/` (not `src/tests/`) so it needs no edit to the crate's
    // module tree — cargo compiles every `tests/*.rs` against the
    // crate's public API as its own binary. That binary links the
    // crate compiled WITHOUT `cfg(test)`, so the `#[cfg(test)]`
    // `fixtures` module is invisible here; seed via the public
    // `db::setup_test_db` + `Db::exec` surface instead. Two articles
    // make the N+1 visible (lazy = 1 + 2; eager = 2).
    let gate = r#"//! Injected by tests/rust_toolchain.rs — query-count gate (roundhouse#40, #27).
use app::db::{self, Db};
use app::{router, schema_sql};

#[tokio::test(flavor = "multi_thread")]
async fn articles_index_is_two_queries_not_n_plus_one() {
    // Fresh per-thread :memory: DB + seed. The handler (axum-test mock
    // transport) polls inline on this thread, so it shares this CONN.
    db::setup_test_db(schema_sql::CREATE_TABLES);
    Db::exec("INSERT INTO articles (title, body, created_at, updated_at) VALUES ('First', 'b1', '2024-01-01', '2024-01-01')");
    Db::exec("INSERT INTO articles (title, body, created_at, updated_at) VALUES ('Second', 'b2', '2024-01-02', '2024-01-02')");
    Db::exec("INSERT INTO comments (article_id, body, commenter, created_at, updated_at) VALUES (1, 'c1', 'me', '2024-01-01', '2024-01-01')");
    Db::exec("INSERT INTO comments (article_id, body, commenter, created_at, updated_at) VALUES (2, 'c2', 'me', '2024-01-02', '2024-01-02')");

    let server = axum_test::TestServer::new(router::router()).unwrap();

    Db::capture_sql_start();
    let resp = server.get("/articles").await;
    let sql = Db::capture_sql_take();

    assert_eq!(resp.status_code(), 200, "GET /articles did not return 200");

    // A per-article equality filter means the lazy accessor fired —
    // the N+1 regression. The eager path batches with `IN (...)`.
    let per_article: Vec<&String> = sql
        .iter()
        .filter(|q| q.contains("FROM comments WHERE article_id = "))
        .collect();
    assert!(
        per_article.is_empty(),
        "N+1 regression: per-article comment queries fired:\n{}\n\nfull SQL log:\n{}",
        per_article.iter().map(|s| s.as_str()).collect::<Vec<_>>().join("\n"),
        sql.join("\n"),
    );

    // Eager path = parent SELECT + one batched comments preload,
    // regardless of how many articles the fixture seeds.
    assert_eq!(
        sql.len(),
        2,
        "expected 2 queries (articles + batched comments IN), got {}:\n{}",
        sql.len(),
        sql.join("\n"),
    );
}
"#;
    let gate_path = scratch.join("tests").join("query_count_gate.rs");
    std::fs::create_dir_all(gate_path.parent().unwrap()).expect("mkdir tests/");
    std::fs::write(&gate_path, gate).expect("write injected gate test");

    let output = Command::new("cargo")
        .arg("test")
        .arg("--test")
        .arg("query_count_gate")
        .arg("--")
        .arg("--nocapture")
        .current_dir(&scratch)
        .output()
        .expect("run cargo test on query-count gate");

    assert!(
        output.status.success(),
        "query-count gate failed on emitted real-blog at {} \
         (eager-load N+1 regression — see roundhouse#40):\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// A block filter and a lambda filter read `action_name`. The dispatcher
/// then calls `assign_action_name`, and the emitted Rust controller must
/// have that method and the `action_name` reader.
#[test]
#[ignore]
fn filters_that_read_action_name_compile() {
    let app_dir = scratch_dir("action-name-app").join("app");
    let copied = Command::new("cp")
        .arg("-R")
        .arg(roundhouse::fixtures::real_blog())
        .arg(&app_dir)
        .status()
        .expect("copy real-blog");
    assert!(copied.success(), "copy real-blog");
    let controller = app_dir.join("app/controllers/articles_controller.rb");
    let source = std::fs::read_to_string(&controller).expect("read controller");
    let edited = source.replacen(
        "  before_action :set_article,",
        "  before_action { @bare = action_name }\n  \
           before_action -> { @own = self.action_name }\n  \
           before_action :set_article,",
        1,
    );
    assert_ne!(source, edited, "the filter edit applies");
    std::fs::write(&controller, edited).expect("write controller");

    let scratch = scratch_dir("action-name");
    generate_project(&app_dir, &scratch);
    let output = Command::new("cargo")
        .arg("check")
        .arg("--quiet")
        .current_dir(&scratch)
        .output()
        .expect("run cargo check");

    assert!(
        output.status.success(),
        "cargo check failed on the emitted project at {}:\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// `<%= render @articles %>` as the view's only read of `@articles`.
/// With no defensive clone to borrow from, the emitted `iter_mut()`
/// borrows the view param itself, so the param must be declared `mut`.
#[test]
#[ignore]
fn single_read_collection_render_compiles() {
    let app_dir = scratch_dir("single-read-render-app").join("app");
    let copied = Command::new("cp")
        .arg("-R")
        .arg(roundhouse::fixtures::real_blog())
        .arg(&app_dir)
        .status()
        .expect("copy real-blog");
    assert!(copied.success(), "copy real-blog");
    let view = app_dir.join("app/views/articles/index.html.erb");
    let source = std::fs::read_to_string(&view).expect("read view");
    let start = source.find("<% if @articles.any? %>").expect("collection guard");
    let end = source[start..].find("<% end %>").expect("guard end") + start + "<% end %>".len();
    let edited = format!("{}<%= render @articles %>{}", &source[..start], &source[end..]);
    assert_eq!(edited.matches("@articles").count(), 1, "the view reads @articles once");
    std::fs::write(&view, edited).expect("write view");

    let scratch = scratch_dir("single-read-render");
    generate_project(&app_dir, &scratch);
    let output = Command::new("cargo")
        .arg("check")
        .arg("--quiet")
        .current_dir(&scratch)
        .output()
        .expect("run cargo check");

    assert!(
        output.status.success(),
        "cargo check failed on the emitted project at {}:\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn real_blog_i18n_locales_run() {
    // The answers `emit_and_run::i18n_locales` checks on CRuby.
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::create_dir_all(emitted.join("tests")).expect("tests dir");
    std::fs::write(
        emitted.join("tests/i18n_probe.rs"),
        r#"use app::errors_ext::Raised;
use app::i18n_locale::I18n;
use app::models::Article;
use serde_json::Value;

#[test]
fn i18n_locales_probe() {
    assert_eq!(Article::lookups(), ["Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"]);
    assert_eq!(Article::polish(), ["1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"]);
    assert_eq!(I18n::locale(), "en");
    assert_eq!([Article::named(Value::from("pl")), Article::named(Value::from("en")), Article::named(Value::Null)], ["Cześć", "Hello", "Hello"]);
    assert_eq!([Article::probe_key(Value::from("greet")), Article::only_key(Value::from("xx"))], ["Hello", "Translation missing: en.probe.only_xx"]);
    let raised = std::panic::catch_unwind(|| Article::named(Value::from("de"))).expect_err("named de raises");
    let raised = raised.downcast_ref::<Raised>().expect("a Raised payload");
    assert_eq!((raised.class, raised.message.as_str()), ("I18n::InvalidLocale", "\"de\" is not a valid locale"));
}
"#,
    )
    .expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "--test", "i18n_probe"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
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
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::create_dir_all(emitted.join("tests")).expect("tests dir");
    std::fs::write(
        emitted.join("tests/record_slice.rs"),
        format!(
            "use app::models::Article;\n\n#[test]\nfn sliced() {{\n    assert_eq!(Article::sliced(), {:?});\n}}\n",
            record_slice_app::EXPECTED
        ),
    )
    .expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "--test", "record_slice"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn real_blog_begin_rescue_runs() {
    // CRuby answers ["ok a", "rescued empty", "other"] and re-raises the TypeError.
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def self.guarded(s)\n    t = s.to_s\n    begin\n      raise ArgumentError, \"empty\" if t.empty?\n      raise TypeError, \"bad\" if t == \"bad\"\n      raise IndexError, \"other\" if t == \"other\"\n      \"ok \" + t\n    rescue ArgumentError => e\n      \"rescued \" + e.message\n    rescue IndexError, KeyError\n      \"other\"\n    end\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::create_dir_all(emitted.join("tests")).expect("tests dir");
    std::fs::write(
        emitted.join("tests/begin_rescue.rs"),
        r#"use app::errors_ext::Raised;
use app::models::Article;

#[test]
fn rescue_clauses_answer_as_ruby() {
    let g = |s: &str| Article::guarded(serde_json::Value::from(s));
    assert_eq!([g("a"), g(""), g("other")], ["ok a", "rescued empty", "other"]);
    let raised = std::panic::catch_unwind(|| g("bad")).expect_err("an unrescued class is raised again");
    let raised = raised.downcast_ref::<Raised>().expect("a Raised payload");
    assert_eq!((raised.class, raised.message.as_str()), ("TypeError", "bad"));
}
"#,
    )
    .expect("write test");
    let output = Command::new("cargo")
        .args(["test", "--test", "begin_rescue"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn real_blog_rescue_from_runs() {
    // Rails answers a missing article with the handler's 404 and an empty body.
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/controllers/articles_controller.rb",
            "class ArticlesController < ApplicationController\n",
            "class ArticlesController < ApplicationController\n  rescue_from(ActiveRecord::RecordNotFound) { head :not_found }\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::create_dir_all(emitted.join("tests")).expect("tests dir");
    std::fs::write(
        emitted.join("tests/rescue_from.rs"),
        r#"use app::db::{self, Db};
use app::{router, schema_sql};

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_record_is_rescued_to_404() {
    db::setup_test_db(schema_sql::CREATE_TABLES);
    Db::exec("INSERT INTO articles (title, body, created_at, updated_at) VALUES ('A', 'Long enough body text', '2026-01-02 03:04:05', '2026-01-03 00:00:00')");
    let server = axum_test::TestServer::new(router::router()).unwrap();
    assert_eq!(server.get("/articles/1").await.status_code(), 200);
    let missing = server.get("/articles/999").await;
    assert_eq!(missing.status_code(), 404);
    assert_eq!(missing.text(), "");
}
"#,
    )
    .expect("write test");
    let output = Command::new("cargo")
        .args(["test", "--test", "rescue_from"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `save` stamps both timestamps on insert and moves `updated_at` alone on update (#1807); it wrote them empty.
#[test]
#[ignore]
fn save_fills_the_timestamps() {
    let (emitted, errors) = emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::create_dir_all(emitted.join("tests")).expect("tests dir");
    std::fs::write(
        emitted.join("tests/save_stamps.rs"),
        r#"use app::db::{self, Db};
use app::models::article::Article;
use app::schema_sql;

#[test]
fn a_saved_record_has_its_timestamps() {
    db::setup_test_db(schema_sql::CREATE_TABLES);
    let mut article = Article::new(std::collections::HashMap::new());
    article.title = Some("Title".to_string());
    article.body = Some("Long enough body text".to_string());
    assert!(article.save());
    let count = |filter: &str| {
        let stmt = Db::prepare(&format!("SELECT COUNT(*) FROM articles WHERE {filter}"));
        assert!(Db::step_pred(stmt));
        let n = Db::column_int(stmt, 0);
        Db::finalize(stmt);
        n
    };
    assert_eq!(count("created_at > '2020' AND updated_at > '2020'"), 1);
    Db::exec("UPDATE articles SET created_at = '2021-01-01 00:00:00', updated_at = '2021-01-01 00:00:00'");
    let mut stored = Article::find(article.id);
    stored.title = Some("Another title".to_string());
    assert!(stored.save());
    assert_eq!(count("title = 'Another title' AND created_at LIKE '2021-01-01%' AND updated_at > '2022'"), 1);
}
"#,
    )
    .expect("write test");
    let output = Command::new("cargo").args(["test", "--test", "save_stamps"]).current_dir(&*emitted).output().expect("run cargo test");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

/// A non-block `content_tag` with options renders as Rails 8.1.4 does
/// (#1780): the app's integration test, run by `cargo test`. Rust's
/// test emit has no `assert_includes`; the probe defines it.
#[test]
#[ignore]
fn content_tag_with_options_renders() {
    let (emitted, errors) = content_tag_options::app(content_tag_options::VIEW).emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1711: a model with no validations, no timestamp columns, or neither
/// builds, and the generated app's `cargo test` passes, its saving test
/// included.
#[test]
#[ignore]
fn a_model_without_validations_or_timestamps_builds_and_saves() {
    for (validated, timestamped) in rust_bare_model::VARIANTS {
        let (emitted, errors) = rust_bare_model::app(validated, timestamped).emit(roundhouse::project::BuildTarget::Rust);
        assert!(errors.is_empty(), "{errors:?}");
        let output = Command::new("cargo").arg("test").current_dir(&*emitted).output().expect("run cargo test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("an_account_saves ... ok"),
            "validated: {validated}, timestamped: {timestamped}\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `link_to_unless`'s block form with a name that is an expression, not a
/// call (`"a" + "b"`), in a block without a parameter and in one whose
/// parameter the block doesn't read: the no-link branch still evaluates
/// the name, and the generated view compiles.
#[test]
#[ignore]
fn a_link_to_unless_block_over_an_expression_name_compiles() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/views/articles/index.html.erb",
            "<% content_for :title, \"Articles\" %>\n",
            "<% content_for :title, \"Articles\" %>\n<% t = @articles.empty? %>\n<%= link_to_unless !t, \"a\" + \"b\", \"/x\" do %>none<% end %>\n<%= link_to_unless !t, \"c\" + \"d\", \"/x\" do |name| %>none<% end %>\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo")
        .arg("check")
        .arg("--quiet")
        .current_dir(&emitted)
        .output()
        .expect("run cargo check");
    assert!(
        output.status.success(),
        "cargo check failed on the emitted project at {}:\n\n=== stderr ===\n{}",
        emitted.display(),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// #1862: `link_to_if` / `link_to_unless` evaluate the url when no link
/// is made, and the generated view still builds and renders as Rails
/// (`link_to_if_eval_order::STRICT_VIEW`): the app's integration test, run by `cargo test`.
#[test]
#[ignore]
fn link_to_if_evaluates_its_url_and_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(link_to_if_eval_order::STRICT_VIEW, link_to_if_eval_order::STRICT_RENDERS).emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1861: `simple_format` with `sanitize: false` renders as Rails 8.1.4
/// does, multibyte texts included (`simple_format::VIEW`): the app's integration test, run by `cargo test`.
#[test]
#[ignore]
fn simple_format_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(simple_format::VIEW, simple_format::RENDERS).emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1865: `link_to` with a url the template computes renders as Rails
/// 8.1.4 does (`link_to_computed_url::VIEW`).
#[test]
#[ignore]
fn link_to_computed_url_renders() {
    let (emitted, errors) = content_tag_options::app_rendering(link_to_computed_url::VIEW, link_to_computed_url::RENDERS).emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1890: a record handed to a route helper inside an output
/// expression renders as Rails 8.1.4 does
/// (`nested_route_helper_record::VIEW`).
#[test]
#[ignore]
fn nested_route_helper_record_renders() {
    let (emitted, errors) = nested_route_helper_record::strict_app().0.emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A template local assigned from the ivar of its own name renders as
/// Rails 8.1.4 does (`ivar_named_local::VIEW`).
#[test]
#[ignore]
fn ivar_named_local_renders() {
    let (emitted, errors) = ivar_named_local::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1909: a record as an `if` condition renders as Rails 8.1.4 does
/// (`record_if_condition::VIEW`).
#[test]
#[ignore]
fn record_if_condition_renders() {
    let (emitted, errors) = record_if_condition::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1909: an assignment as the `if` condition, the record read in the
/// branch, renders as Rails 8.1.4 does (`record_if_condition::ASSIGN_VIEW`).
#[test]
#[ignore]
fn record_if_assignment_renders() {
    let (emitted, errors) = record_if_condition::strict_assign_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1898: a record in a local the template assigns, handed to
/// `link_to`'s url helper, renders as Rails 8.1.4 does
/// (`link_to_template_local::VIEW`).
#[test]
#[ignore]
fn link_to_template_local_renders() {
    let (emitted, errors) = link_to_template_local::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1910: a block with no parameter renders as Rails 8.1.4 does
/// (`each_no_param::VIEW`).
#[test]
#[ignore]
fn each_no_param_renders() {
    let (emitted, errors) = each_no_param::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// A no-parameter block over a partial's local builds and renders
/// as Rails 8.1.4 does (`each_no_param::strict_partial_local_app`).
#[test]
#[ignore]
fn each_no_param_partial_local_renders() {
    let (emitted, errors) = each_no_param::strict_partial_local_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// An empty `map` block maps each element to nil, as Rails 8.1.4
/// does (`each_no_param::EMPTY_MAP_VIEW`).
#[test]
#[ignore]
fn each_no_param_empty_map_renders() {
    let (emitted, errors) = each_no_param::strict_empty_map_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1910: a block whose only parameter is a rest (`|*args|`) doesn't
/// take the `_` closure a block with no parameter takes, so the rest
/// isn't left unbound (`each_no_param::REST_VIEW`).
#[test]
fn each_no_param_rest_blocks_keep_their_parameter() {
    let (emitted, _errors) = each_no_param::strict_rest_app().emit(roundhouse::project::BuildTarget::Rust);
    let mut view = String::new();
    let mut stack = vec![emitted.join("src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read emitted dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().contains("probes") && path.extension().is_some_and(|x| x == "rs") {
                view.push_str(&std::fs::read_to_string(&path).expect("read view"));
            }
        }
    }
    assert!(view.contains("args"), "no probes view found");
    assert!(!view.contains("|_|"), "{view}");
}

/// #1921: an `unless` with no `else` in a view renders as Rails 8.1.4
/// does (`view_unless_no_else::VIEW`).
#[test]
#[ignore]
fn view_unless_no_else_renders() {
    let (emitted, errors) = view_unless_no_else::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1937: a view reading a nullable string column with `==`, `!=`,
/// `empty?` and `length` renders as Rails 8.1.4 does
/// (`nilable_string_view::VIEW`).
#[test]
#[ignore]
fn nilable_string_view_renders() {
    let (emitted, errors) = nilable_string_view::strict_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1937: with the column nil, `==` and `!=` render as Rails 8.1.4
/// does (`nilable_string_view::NIL_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_renders() {
    let (emitted, errors) = nilable_string_view::strict_nil_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1950: a nil column against a String literal on the left renders as
/// Rails 8.1.4 does (`nilable_string_view::NIL_LEFT_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_left_renders() {
    let (emitted, errors) = nilable_string_view::strict_nil_left_app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

fn assert_page_test_passes(app: emit_and_run::Overlay) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("probes_controller_test.rs");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo").args(["test", "content_tag_renders"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1935: a local assigned in a condition is tested when it may be nil and read after the `if` (`condition_assign`).
#[test]
#[ignore]
fn condition_assignments_render() {
    let view = [condition_assign::RECORD_VIEW, condition_assign::NILABLE_VIEW].concat();
    assert_page_test_passes(condition_assign::app(&view, &[condition_assign::RECORD_RENDERS, condition_assign::NILABLE_RENDERS].concat()));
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
    let (emitted, errors) = app_helpers_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("controller test");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1671: a record time's `iso8601`, bare, in the tag builder, in `time_tag`
/// and in a helper, is Rails' text (`record_time_iso8601_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_record_time_iso8601_renders() {
    let (emitted, errors) = record_time_iso8601_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/articles_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("controller test");
    source.push_str("\nfn assert_includes(body: String, want: &str) {\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo")
        .args(["test", "content_tag_renders"])
        .current_dir(&*emitted)
        .output()
        .expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("content_tag_renders ... ok"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #938: `&.` on a receiver that is no plain read answers as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    let (emitted, errors) = safe_navigation_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo").args(["test", "safe_navigation"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("2 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo").args(["test", "active_storage"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("2 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    let (emitted, errors) = module_methods_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo").args(["test", "module"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("3 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    let (emitted, errors) = own_to_param_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = emitted.join("src/tests/probes_controller_test.rs");
    let mut source = std::fs::read_to_string(&test).expect("controller test");
    source.push_str("\nfn assert_includes(body: String, want: impl AsRef<str>) {\n    let want = want.as_ref();\n    assert!(body.contains(want), \"missing {want} in {body}\");\n}\n");
    std::fs::write(&test, source).expect("write probe");
    let output = Command::new("cargo").args(["test", "to_param"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("5 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Rust);
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo").args(["test", "tests::article::"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains(&format!("{} passed", rows.len())), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1719: what Ruby lets share one place and Rust gives one type answers as Rails 8.1.4 does (`value_slots_app`).
#[test]
#[ignore]
fn real_blog_value_slots_run() {
    let (emitted, errors) = value_slots_app::app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let output = Command::new("cargo").args(["test", "value_slots"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("7 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1719: Rust has no default arguments, so a call writes the default in; one that is computed is not written as 0 or "".
#[test]
fn a_computed_default_is_reported_at_the_call_that_needs_it() {
    let errors = |call: &str| {
        let method = format!("  def self.sized(n = Time.now.year)\n    n + 1\n  end\n\n  def grown\n    Article.sized{call}\n  end\n");
        emit_and_run::real_blog()
            .edit("app/models/article.rb", "  validates :title, presence: true\n", &format!("  validates :title, presence: true\n\n{method}"))
            .write("sig/article.rbs", "class Article < ApplicationRecord\n  def self.sized: (?Integer n) -> Integer\n  def grown: () -> Integer\nend\n")
            .emit(roundhouse::project::BuildTarget::Rust)
            .1
    };
    let omitted = errors("");
    assert!(omitted.iter().any(|e| e.contains("default argument not supported (rust)")), "{omitted:?}");
    let given = errors("(4)");
    assert!(given.is_empty(), "{given:?}");
}

/// #530: a session read kept in a local is asked for nil, converted and called as the String or nil it is.
#[test]
#[ignore]
fn real_blog_session_locals_run() {
    let source = r##"module Probe
  def self.seen(store)
    raw = store[:visits]
    raw.nil? ? "never" : raw.to_s
  end

  def self.shout(store)
    raw = store[:visits]
    return "none" if raw.nil?
    "#{raw.upcase}/#{raw}"
  end

  def self.shown(store)
    raw = store[:visits]
    "<#{raw}>"
  end

  def self.converted(store)
    raw = store[:visits]
    raw.clone
    raw.to_s
  end

  def self.loud(store)
    raw = store[:visits]
    if raw
      if raw.length > 2
        raw = store[:visits]
      end
      raw.upcase
    else
      "none"
    end
  end

  def self.again(store)
    raw = store[:visits]
    if raw
      if raw.length > 2
        raw = store[:missing]
      end
      "[#{raw}]"
    else
      "none"
    end
  end
end
"##;
    let signature = "(ActionDispatch::Session store) -> String";
    let rbs = format!("module Probe\n  def self.seen: {signature}\n  def self.shout: {signature}\n  def self.shown: {signature}\n  def self.converted: {signature}\n  def self.loud: {signature}\n  def self.again: {signature}\nend\n");
    let methods = roundhouse::runtime_src::parse_methods_with_rbs(source, &rbs).expect("parse");
    let module = roundhouse::emit::rust::emit_runtime_module(&methods).expect("emit");
    // Its build is the test of an attribute written as a literal nil, too (#1719).
    let (emitted, errors) = emit_and_run::real_blog()
        .edit("app/controllers/articles_controller.rb", "    @article = Article.new\n", "    @article = Article.new(title: nil, body: \"x\")\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.is_empty(), "{errors:?}");
    let test = r##"
#[test]
fn session_locals() {
    let mut store = Session::new();
    let ask = |s: &Session| [seen(s.clone()), shout(s.clone()), shown(s.clone()), converted(s.clone()), again(s.clone()), loud(s.clone())].join(" ");
    assert_eq!(ask(&store), "never none <>  none none");
    store.set("visits", "twice".to_string());
    assert_eq!(ask(&store), "twice TWICE/twice <twice> twice [] TWICE");
}
"##;
    std::fs::write(emitted.join("src/session_probe.rs"), format!("use crate::session::Session;\n{module}{test}")).expect("write probe");
    let lib = emitted.join("src/lib.rs");
    let root = std::fs::read_to_string(&lib).expect("lib.rs");
    std::fs::write(&lib, format!("{root}\n#[cfg(test)]\nmod session_probe;\n")).expect("write lib.rs");
    let output = Command::new("cargo").args(["test", "session_locals"]).current_dir(&*emitted).output().expect("run cargo test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("session_locals ... ok"), "{module}\n{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

#[test]
fn a_controllers_session_is_reported() {
    let (_, errors) = emit_and_run::real_blog()
        .edit("app/controllers/articles_controller.rb", "  def index\n", "  def index\n    @seen = session[:seen]\n")
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("session not supported (rust)")), "{errors:?}");
}
