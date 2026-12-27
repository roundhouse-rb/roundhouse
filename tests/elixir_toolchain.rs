//! Elixir toolchain integration test — emit forcing function.
//!
//! Generates the emitted Elixir project and runs `mix compile` in it.
//! As of Phase D the v2 overlay (`V2.*`) emits unconditionally, so a
//! default emit covers both the legacy v1 app shell and the v2 stack;
//! these tests compile (and `mix test`) the whole tree.
//!
//! Marked `#[ignore]` since first-ever run downloads Elixir's
//! build artifacts. Explicit invocation:
//!
//!     cargo test --test elixir_toolchain -- --ignored --nocapture

#[path = "support/scratch.rs"]
mod scratch;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/active_storage_tables_app.rs"]
#[allow(dead_code)]
mod active_storage_tables_app;
#[path = "support/core_calls_app.rs"]
#[allow(dead_code)]
mod core_calls_app;
#[path = "support/module_methods_app.rs"]
#[allow(dead_code)]
mod module_methods_app;
#[path = "support/own_to_param_app.rs"]
#[allow(dead_code)]
mod own_to_param_app;
#[path = "support/safe_navigation_app.rs"]
#[allow(dead_code)]
mod safe_navigation_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;
#[path = "support/namespaced_serializer.rs"]
mod namespaced_serializer;

use roundhouse::emit::elixir;
use roundhouse::ingest::ingest_app;

/// Serialize the heavy `mix` work. cargo runs these `#[ignore]` tests in
/// parallel; several concurrent `mix deps.get` / `mix compile` / `mix test`
/// runs (esp. the multiple real-blog scratches) contend on Hex fetches and
/// CPU, causing intermittent compile failures that pass on isolated re-run
/// (see `project_elixir_ci_intermittent`). A process-wide lock makes the
/// suite deterministic; the per-test cost is dwarfed by the mix runs.
static MIX_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the mix serialization lock (poison-tolerant — a panicking test
/// shouldn't wedge the rest).
fn mix_guard() -> std::sync::MutexGuard<'static, ()> {
    MIX_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-elixir-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = elixir::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

fn mix_deps_get(scratch: &Path) {
    let output = Command::new("mix")
        .arg("deps.get")
        .current_dir(scratch)
        .env("MIX_ENV", "test")
        // Hex package fetches need a cache; isolate per-test to
        // avoid parallel `mix local.hex` races on fresh runners.
        .env("MIX_HOME", scratch.join(".mix"))
        .output()
        .expect("run mix deps.get");
    assert!(
        output.status.success(),
        "mix deps.get failed at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn assert_mix_compile_passes(fixture: &str, scratch: &Path) {
    mix_deps_get(scratch);
    let output = Command::new("mix")
        .arg("compile")
        .arg("--warnings-as-errors")
        .current_dir(scratch)
        .env("MIX_HOME", scratch.join(".mix"))
        .output()
        .expect("run mix compile");

    assert!(
        output.status.success(),
        "mix compile failed on emitted {fixture} project at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn tiny_blog_mix_compile_passes() {
    let _g = mix_guard();
    let fixture = Path::new("fixtures/tiny-blog");
    let scratch = scratch_dir("tiny-blog");
    generate_project(fixture, &scratch);
    assert_mix_compile_passes("tiny-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_mix_compile_passes() {
    let _g = mix_guard();
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-compile");
    generate_project(fixture, &scratch);
    assert_mix_compile_passes("real-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_mix_test_passes() {
    // Phase 2 forcing function: emit real-blog, run `mix test`,
    // assert zero failures. Phase-3 tests are tagged `:skip`.
    let _g = mix_guard();
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-test");
    generate_project(fixture, &scratch);
    // The native runtime must execute the shared helper, not merely compile
    // an unsupported-loop sentinel. Expected labels follow Rails' lexical
    // /^1(\.0+)?$/ rule, not numeric parsing or our implementation.
    std::fs::write(
        scratch.join("test/formatted_pluralize_test.exs"),
        r#"
defmodule FormattedPluralizeTest do
  use ExUnit.Case, async: true

  test "formatted count labels" do
    for {count, expected} <- [
      {"1", "1 word"}, {"1.0", "1.0 word"}, {"1.00", "1.00 word"},
      {"01", "01 words"}, {"1.", "1. words"}, {"10.", "10. words"},
      {"10.0", "10.0 words"}, {"1.01", "1.01 words"},
      {"1.0002", "1.0002 words"}, {"1,001", "1,001 words"}, {"", " words"},
      {"2\n1.0\n", "2\n1.0\n word"}, {"1\r\n", "1\r\n words"},
      {"1.٠", "1.٠ words"}
    ] do
      assert Inflector.pluralize_formatted(count, "word") == expected
    end
  end
end
"#,
    )
    .expect("write formatted-count test");
    mix_deps_get(&scratch);

    let output = Command::new("mix")
        .arg("test")
        .current_dir(&scratch)
        .env("MIX_HOME", scratch.join(".mix"))
        .output()
        .expect("run mix test");

    assert!(
        output.status.success(),
        "mix test failed on emitted real-blog at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    eprintln!(
        "elixir real-blog suite:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
#[ignore]
fn real_blog_i18n_locales_run() {
    // The answers `emit_and_run::i18n_locales` checks on CRuby.
    let _g = mix_guard();
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("test/i18n_probe_test.exs"), r#"
defmodule I18nProbeTest do
  use ExUnit.Case, async: false

  test "locales" do
    assert Article.lookups() == ["Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"]
    assert Article.polish() == ["1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"]
    assert to_string(I18n.locale()) == "en"
    assert [Article.named("pl"), Article.named("en"), Article.named(nil)] == ["Cześć", "Hello", "Hello"]
    assert [Article.probe_key("greet"), Article.only_key("xx")] == ["Hello", "Translation missing: en.probe.only_xx"]
    error = assert_raise I18n.InvalidLocale, fn -> Article.named("de") end
    assert error.message == "\"de\" is not a valid locale"
  end

  test "another request reads the table the first one loaded" do
    Article.lookups()
    assert Task.async(fn -> {Process.get(:i18n_table_loaded), :persistent_term.get(:i18n_table_loaded, nil)} end) |> Task.await() == {nil, true}
  end
end
"#).expect("write probe");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/i18n_probe_test.exs"])
        .current_dir(&*emitted)
        .env("MIX_HOME", emitted.join(".mix"))
        .output()
        .expect("run mix test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The production connection answers as Rails' SQLite adapter configures its own
/// (`DEFAULT_PRAGMAS`): WAL journal, `synchronous` NORMAL. SQLite's defaults (a
/// rollback journal, FULL; exqlite's build changes neither) cost every committed
/// write an fsync of the database and one of its journal.
#[test]
#[ignore]
fn real_blog_production_db_opens_in_wal_with_synchronous_normal() {
    let _g = mix_guard();
    let (emitted, errors) =
        emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("test/pragma_probe_test.exs"), r#"
defmodule PragmaProbeTest do
  use ExUnit.Case, async: false

  test "the production connection uses WAL and synchronous NORMAL" do
    path = Path.join(File.cwd!(), "storage/pragma_probe.sqlite3")
    File.mkdir_p!(Path.dirname(path))
    for suffix <- ["", "-wal", "-shm", "-journal"], do: File.rm(path <> suffix)
    # The file a server boots on: it exists already, in the rollback journal, with its tables (so the
    # opener skips the schema), and the opener alone can turn it to WAL.
    {:ok, seed} = Exqlite.Sqlite3.open(path)
    :ok = Exqlite.Sqlite3.execute(seed, "CREATE TABLE seeded (id INTEGER PRIMARY KEY)")
    :ok = Exqlite.Sqlite3.close(seed)
    :ok = Roundhouse.Db.open_production_db(path, "")
    conn = :persistent_term.get({Roundhouse.Db, :conn})

    pragma = fn sql ->
      {:ok, stmt} = Exqlite.Sqlite3.prepare(conn, sql)
      {:row, [value]} = Exqlite.Sqlite3.step(conn, stmt)
      :ok = Exqlite.Sqlite3.release(conn, stmt)
      value
    end

    assert {pragma.("PRAGMA journal_mode"), pragma.("PRAGMA synchronous")} == {"wal", 1}
  end
end
"#).expect("write probe");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/pragma_probe_test.exs"])
        .current_dir(&*emitted)
        .env("MIX_HOME", emitted.join(".mix"))
        .output()
        .expect("run mix test");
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
    let _g = mix_guard();
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("test/record_slice_probe_test.exs"), r#"
defmodule RecordSliceProbeTest do
  use ExUnit.Case, async: false

  test "slice" do
    assert Article.sliced() == ["2", "Sliced", "7", "1", "Other", "3", "Bound", "5", "4", "A comment body."]
  end
end
"#).expect("write probe");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/record_slice_probe_test.exs"])
        .current_dir(&*emitted)
        .env("MIX_HOME", emitted.join(".mix"))
        .output()
        .expect("run mix test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// #2087: the serializer modules a namespaced controller's renders call
/// are emitted, and write what the gem writes for a record.
#[test]
#[ignore]
fn real_blog_namespaced_serializer_render_runs() {
    let _g = mix_guard();
    let (emitted, errors) = namespaced_serializer::overlay().emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("test/namespaced_serializer_probe_test.exs"), r#"
defmodule NamespacedSerializerProbeTest do
  use ExUnit.Case, async: false

  test "serializers" do
    record = %{id: 7, title: "Seven"}
    assert ArticleSerializer.as_json_str(ArticleSerializer.new(record)) == ~s({"id":7,"title":"Seven"})
    assert Api.ArticleSerializer.as_json_str(Api.ArticleSerializer.new(record)) == ~s({"id":7})
  end
end
"#).expect("write probe");
    assert_mix_compile_passes("real-blog with a namespaced serializer render", &emitted);
    let output = Command::new("mix")
        .args(["test", "test/namespaced_serializer_probe_test.exs"])
        .current_dir(&*emitted)
        .env("MIX_HOME", emitted.join(".mix"))
        .output()
        .expect("run mix test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// #938: `&.` on a receiver that is no plain read answers as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    let _mix = mix_guard();
    let (emitted, errors) = safe_navigation_app::app().emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/article_test.exs"])
        .env("MIX_ENV", "test")
        .current_dir(&*emitted)
        .output()
        .expect("run mix test");
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("2 tests, 0 failures") || text.contains("2 passed"), "{text}");
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let _mix = mix_guard();
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/article_test.exs"])
        .env("MIX_ENV", "test")
        .current_dir(&*emitted)
        .output()
        .expect("run mix test");
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains("2 tests, 0 failures") || text.contains("2 passed"), "{text}");
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Elixir);
    let _mix = mix_guard();
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    mix_deps_get(&emitted);
    let output = Command::new("mix")
        .args(["test", "test/article_test.exs"])
        .env("MIX_ENV", "test")
        .current_dir(&*emitted)
        .output()
        .expect("run mix test");
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    assert!(text.contains(&format!("{} tests, 0 failures", rows.len())) || text.contains(&format!("{} passed", rows.len())), "{text}");
}

fn mix_test(app: emit_and_run::Overlay) -> String {
    let _mix = mix_guard();
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Elixir);
    assert!(errors.is_empty(), "{errors:?}");
    mix_deps_get(&emitted);
    let output = Command::new("mix").args(["test"]).env("MIX_ENV", "test").current_dir(&*emitted).output().expect("run mix test");
    let text = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{text}");
    text
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    let text = mix_test(module_methods_app::elixir_app());
    assert!(text.contains("0 failures"), "{text}");
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    mix_test(own_to_param_app::app());
}
