//! Kotlin toolchain integration test — emit-then-compile forcing function.
//!
//! Generates the emitted Kotlin/Gradle project for real-blog into a scratch
//! directory and runs `gradle compileKotlin` against it — the Kotlin analog
//! of `crystal build --no-codegen` (`crystal_toolchain.rs`): full parse +
//! type-check of every emitted source against the real Javalin / sqlite-jdbc
//! classpath, without producing the final distribution. Bare `kotlinc` can't
//! be used because `Server.kt` imports `io.javalin.*`, so the build has to go
//! through Gradle (which resolves the declared dependencies).
//!
//! Requires a JDK (17+) and a `gradle` on PATH. CI provides both via
//! `actions/setup-java` + `gradle/actions/setup-gradle`; locally, set
//! `JAVA_HOME` (or `KOTLIN_JAVA_HOME`) and have `gradle` installed.
//!
//! Marked `#[ignore]` so the default `cargo test` run stays fast. Run:
//!
//!     cargo test --test kotlin_toolchain -- --ignored --nocapture

#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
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
#[path = "support/false_or_default_app.rs"]
#[allow(dead_code)]
mod false_or_default_app;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/jvm_accessor_app.rs"]
#[allow(dead_code)]
mod jvm_accessor_app;
#[path = "support/mixed_ivar_app.rs"]
#[allow(dead_code)]
mod mixed_ivar_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;
#[path = "support/ts_controller_ivars.rs"]
#[allow(dead_code)]
mod ts_controller_ivars;

use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::emit::kotlin;
use roundhouse::ingest::ingest_app;

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-kotlin-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = kotlin::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

/// `gradle compileKotlin` over the emitted project. Honors `KOTLIN_JAVA_HOME`
/// then `JAVA_HOME` for the JDK. Uses the default `GRADLE_USER_HOME` so CI's
/// `setup-gradle` dependency cache applies (this test is the only Gradle
/// consumer, so there's no parallel cache race to isolate).
fn run_gradle_compile(scratch: &Path) -> std::process::Output {
    let java_home = std::env::var("KOTLIN_JAVA_HOME")
        .or_else(|_| std::env::var("JAVA_HOME"))
        .ok();

    let mut cmd = Command::new("gradle");
    cmd.arg("compileKotlin")
        .arg("--console=plain")
        .arg("--no-daemon")
        .arg("-q")
        .current_dir(scratch);
    if let Some(jh) = java_home {
        cmd.env("JAVA_HOME", jh);
    }
    cmd.output().expect("run gradle compileKotlin")
}

fn assert_kotlin_compiles(fixture: &str, scratch: &Path) {
    let output = run_gradle_compile(scratch);
    assert!(
        output.status.success(),
        "gradle compileKotlin failed on emitted {fixture} at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn real_blog_kotlin_compiles() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog");
    generate_project(fixture, &scratch);
    assert_kotlin_compiles("real-blog", &scratch);
}

/// Execution leg: `gradle test` over the emitted project runs the
/// TRANSPILED real-blog suite (article/comment model tests + controller
/// dispatch tests) under JUnit 5 against an in-memory SQLite database —
/// compile-clean is necessary but not sufficient; this catches runtime
/// contract drift (fixture loading, Router.match dispatch, the
/// RoundhouseTestCase harness). Sibling of swift's
/// `real_blog_swift_tests_pass` and the crystal/rust/go/ruby/python/
/// elixir/typescript execution legs.
#[test]
#[ignore]
fn real_blog_kotlin_tests_pass() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-test");
    generate_project(fixture, &scratch);

    let java_home = std::env::var("KOTLIN_JAVA_HOME")
        .or_else(|_| std::env::var("JAVA_HOME"))
        .ok();
    let mut cmd = Command::new("gradle");
    cmd.arg("test").arg("--console=plain").arg("--no-daemon").current_dir(&scratch);
    if let Some(jh) = java_home {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
    assert!(
        output.status.success(),
        "gradle test failed on emitted real-blog at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    // Defense against issue #4: `gradle test` exits 0 when the test
    // source set discovers no JUnit classes. real-blog carries 21 tests
    // across 4 suites; require the full floor so emit-routing can't
    // silently drop a test class.
    let results_dir = scratch.join("build/test-results/test");
    let mut total = 0usize;
    if let Ok(entries) = std::fs::read_dir(&results_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("xml") {
                continue;
            }
            if let Ok(xml) = std::fs::read_to_string(&path) {
                total += parse_testsuite_count(&xml);
            }
        }
    }
    assert!(
        total >= 21,
        "expected >= 21 real-blog tests to run, got {total}\nresults dir: {}",
        results_dir.display(),
    );
}

/// Extract the `tests="N"` attribute from a JUnit `<testsuite …>` element.
fn parse_testsuite_count(xml: &str) -> usize {
    let Some(idx) = xml.find("<testsuite ") else {
        return 0;
    };
    let tail = &xml[idx..];
    let Some(attr_idx) = tail.find("tests=\"") else {
        return 0;
    };
    let rest = &tail[attr_idx + "tests=\"".len()..];
    let end = rest.find('"').unwrap_or(0);
    rest[..end].parse::<usize>().unwrap_or(0)
}

#[test]
#[ignore]
fn real_blog_i18n_locales_run() {
    // The answers `emit_and_run::i18n_locales` checks on CRuby, but for a String
    // locale named in an error: Kotlin has no Symbol apart from String, so `"de"` shows as `:de`.
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("src/test/kotlin/I18nProbeTest.kt"), r#"package roundhouse

class I18nProbeTest {
    private fun expect(what: String, got: Any?, want: Any?) {
        if (got != want) throw AssertionError("$what: $got")
    }

    @org.junit.jupiter.api.Test
    fun localesAnswerAsRails() {
        expect("lookups", Article.lookups(), listOf("Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"))
        expect("polish", Article.polish(), listOf("1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"))
        expect("restored", I18n.locale(), "en")
        expect("named", listOf(Article.named("pl"), Article.named("en"), Article.named(null)), listOf("Cześć", "Hello", "Hello"))
        expect("dynamic", listOf(Article.probeKey("greet"), Article.onlyKey("xx")), listOf("Hello", "Translation missing: en.probe.only_xx"))
        val e = org.junit.jupiter.api.assertThrows<InvalidLocale> { Article.named("de") }
        expect("named de", e.message, ":de is not a valid locale")
    }
}
"#).expect("write probe test");
    let mut cmd = Command::new("gradle");
    cmd.args(["test", "--tests", "roundhouse.I18nProbeTest", "--console=plain", "--no-daemon", "-q"]).current_dir(&emitted);
    if let Ok(jh) = std::env::var("KOTLIN_JAVA_HOME").or_else(|_| std::env::var("JAVA_HOME")) {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Every production connection answers as Rails' SQLite adapter configures its own
/// (`DEFAULT_PRAGMAS`): WAL journal, `synchronous` NORMAL. SQLite's defaults (a
/// rollback journal, FULL) cost every committed write an fsync of the database
/// and one of its journal.
#[test]
#[ignore]
fn real_blog_production_db_opens_in_wal_with_synchronous_normal() {
    let (emitted, errors) =
        emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("src/test/kotlin/PragmaProbeTest.kt"), r#"package roundhouse

class PragmaProbeTest {
    private fun pragmas(): Pair<String, Long> {
        val journal = Db.prepare("PRAGMA journal_mode")
        val synchronous = Db.prepare("PRAGMA synchronous")
        Db.stepPred(journal)
        Db.stepPred(synchronous)
        val seen = Db.columnText(journal, 0) to Db.columnInt(synchronous, 0)
        Db.finalize(journal)
        Db.finalize(synchronous)
        return seen
    }

    @org.junit.jupiter.api.Test
    fun productionConnectionsUseWalAndNormal() {
        val path = java.io.File("storage/pragma_probe.sqlite3").absoluteFile
        path.parentFile.mkdirs()
        listOf("", "-wal", "-shm", "-journal").forEach { java.io.File(path.path + it).delete() }
        // The file a server boots on: it exists already, in the rollback journal, with its tables,
        // and the opener alone can turn it to WAL.
        java.sql.DriverManager.getConnection("jdbc:sqlite:${path.path}").use { seed ->
            seed.createStatement().use { it.execute("CREATE TABLE seeded (id INTEGER PRIMARY KEY)") }
        }
        Db.openProductionDb(path.path)
        // Each thread opens its own connection: three threads, three connections.
        val seen = arrayOfNulls<Pair<String, Long>>(3)
        val threads = (0 until 3).map { i -> Thread { seen[i] = pragmas() } }
        threads.forEach { it.start() }
        threads.forEach { it.join() }
        if (seen.toList() != List(3) { "wal" to 1L }) throw AssertionError("journal_mode/synchronous: ${seen.toList()}")
    }
}
"#).expect("write probe test");
    let mut cmd = Command::new("gradle");
    cmd.args([
        "test",
        "--tests",
        "roundhouse.PragmaProbeTest",
        "--console=plain",
        "--no-daemon",
        "-q",
    ])
    .current_dir(&emitted);
    if let Ok(jh) = std::env::var("KOTLIN_JAVA_HOME").or_else(|_| std::env::var("JAVA_HOME")) {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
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
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(emitted.join("src/test/kotlin/RecordSliceProbeTest.kt"), r#"package roundhouse

class RecordSliceProbeTest {
    @org.junit.jupiter.api.Test
    fun sliceAnswersAsRails() {
        val got = Article.sliced()
        if (got != listOf("2", "Sliced", "7", "1", "Other", "3", "Bound", "5", "4", "A comment body.")) throw AssertionError("sliced: $got")
    }
}
"#).expect("write probe test");
    let mut cmd = Command::new("gradle");
    cmd.args(["test", "--tests", "roundhouse.RecordSliceProbeTest", "--console=plain", "--no-daemon", "-q"]).current_dir(&emitted);
    if let Ok(jh) = std::env::var("KOTLIN_JAVA_HOME").or_else(|_| std::env::var("JAVA_HOME")) {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn controller_ivars_named_like_base_state_compile() {
    // An app controller's `@status`, `@location` and `@headers` (its own,
    // ApplicationController's and a concern's) compile next to the runtime
    // base's members of those names (#1625).
    let (emitted, errors) = ts_controller_ivars::overlay().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    assert_kotlin_compiles("an app controller with ivars named like the base's state", &emitted);
}

const PROBES_TEST: &str = "require \"test_helper\"\n\nclass ProbesControllerTest < ActionDispatch::IntegrationTest\n  test \"show renders\" do\n    get \"/show\"\n    assert_response :success\n  end\nend\n";

#[test]
#[ignore]
fn controller_ivars_named_like_base_state_render() {
    // The three names render on the page, and the response is as Rails
    // leaves it: 200, no Location (#1625).
    // A test file, so the emit writes the test sources the probe joins.
    let (emitted, errors) = ts_controller_ivars::overlay()
        .write("test/controllers/probes_controller_test.rb", PROBES_TEST)
        .emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let body = serde_json::to_string(ts_controller_ivars::BODY).unwrap();
    std::fs::write(
        emitted.join("src/test/kotlin/ControllerIvarsProbeTest.kt"),
        format!(
            "package roundhouse\n\nclass ControllerIvarsProbeTest {{\n    @org.junit.jupiter.api.Test\n    fun rendersAsRails() {{\n        val c = ProbesController()\n        c.requestMethod = \"GET\"\n        c.processAction(\"show\")\n        if (c.status != 200L) throw AssertionError(\"status: ${{c.status}}\")\n        if (c.location != null) throw AssertionError(\"location: ${{c.location}}\")\n        if (c.body != {body}) throw AssertionError(\"body: ${{c.body}}\")\n    }}\n}}\n"
        ),
    )
    .expect("write probe test");
    let mut cmd = Command::new("gradle");
    cmd.args(["test", "--tests", "roundhouse.ControllerIvarsProbeTest", "--console=plain", "--no-daemon", "-q"]).current_dir(&emitted);
    if let Ok(jh) = std::env::var("KOTLIN_JAVA_HOME").or_else(|_| std::env::var("JAVA_HOME")) {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_probe(app: emit_and_run::Overlay, name: &str, body: &str) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    std::fs::write(
        emitted.join(format!("src/test/kotlin/{name}.kt")),
        format!("package roundhouse\n\nclass {name} {{\n    @org.junit.jupiter.api.Test\n    fun answersAsRuby() {{\n{body}    }}\n}}\n"),
    )
    .expect("write probe test");
    let mut cmd = Command::new("gradle");
    cmd.args(["test", "--tests", &format!("roundhouse.{name}"), "--console=plain", "--no-daemon", "-q"]).current_dir(&emitted);
    if let Ok(jh) = std::env::var("KOTLIN_JAVA_HOME").or_else(|_| std::env::var("JAVA_HOME")) {
        cmd.env("JAVA_HOME", jh);
    }
    let output = cmd.output().expect("run gradle test");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore]
fn false_takes_the_default_of_an_or() {
    run_probe(false_or_default_app::probe_app(), "OrProbeTest", r#"        val got = Article.orAnswers()
        val want = listOf<Any?>("none", "none", true, "s", 0L, "d", "d", "x", true, true, true, "d", true, "last", "x", "x", "filled", "x", true, false)
        if (got != want) throw AssertionError("or: $got")
"#);
}

#[test]
#[ignore]
fn mixed_ivars_run() {
    run_probe(mixed_ivar_app::probe_app(), "MixedIvarProbeTest", r#"        val got = Widget.tagAnswers()
        val want = listOf<Any?>(true, "none", "tag=none", 2L, "tag=2", false, 5L, "ABC", "new", "new", 3L, 3L, 1.5, 0L, "b")
        if (got != want) throw AssertionError("ivars: $got")
        for ((action, page) in listOf("show" to "s", "count" to "5", "owner" to "7")) {
            val c = ProbesController()
            c.requestMethod = "GET"
            c.processAction(action)
            if (!c.body.toString().contains("<p>$page</p>")) throw AssertionError("$action: ${c.body}")
        }
"#);
}

#[test]
#[ignore]
fn methods_named_as_accessors_run() {
    run_probe(jvm_accessor_app::probe_app(), "AccessorProbeTest", r#"        val got = Widget.accessorAnswers()
        val want = listOf<Any?>("gslredtruekept", "red", "s", "n:w", "w", "5", "no argument")
        if (got != want) throw AssertionError("accessors: $got")
        val c = ProbesController()
        c.requestMethod = "GET"
        c.processAction("show")
        if (!c.body.toString().contains("<p>lp</p>")) throw AssertionError("show: ${c.body}")
"#);
}

/// #938: `&.` on a receiver that is no plain read, and a write through one, answer as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    for app in [safe_navigation_app::app(), safe_navigation_app::writes_app()] {
        let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Kotlin);
        assert!(errors.is_empty(), "{errors:?}");
        let mut gradle = Command::new("gradle");
        gradle.args(["--no-daemon", "--console=plain", "test", "--tests", "*ArticleTest"]).current_dir(&*emitted);
        if let Ok(home) = std::env::var("KOTLIN_JAVA_HOME") {
            gradle.env("JAVA_HOME", home);
        }
        let output = gradle
            .output()
            .expect("run gradle test");
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let report = std::fs::read_to_string(emitted.join("build/test-results/test/TEST-roundhouse.ArticleTest.xml")).expect("test report");
        assert_eq!(parse_testsuite_count(&report), 2, "{report}");
    }
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let mut gradle = Command::new("gradle");
    gradle.args(["--no-daemon", "--console=plain", "test", "--tests", "*ArticleTest"]).current_dir(&*emitted);
    if let Ok(home) = std::env::var("KOTLIN_JAVA_HOME") {
        gradle.env("JAVA_HOME", home);
    }
    let output = gradle
        .output()
        .expect("run gradle test");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let report = std::fs::read_to_string(emitted.join("build/test-results/test/TEST-roundhouse.ArticleTest.xml")).expect("test report");
    assert_eq!(parse_testsuite_count(&report), 2, "{report}");
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    let (emitted, errors) = module_methods_app::app().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let mut gradle = Command::new("gradle");
    gradle.args(["--no-daemon", "--console=plain", "test", "--tests", "*ArticleTest"]).current_dir(&*emitted);
    if let Ok(home) = std::env::var("KOTLIN_JAVA_HOME") {
        gradle.env("JAVA_HOME", home);
    }
    let output = gradle.output()
        .expect("run gradle test");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let ran: usize = ["ArticleTest"]
        .iter()
        .map(|class| std::fs::read_to_string(emitted.join(format!("build/test-results/test/TEST-roundhouse.{class}.xml"))).expect("test report"))
        .map(|report| parse_testsuite_count(&report))
        .sum();
    assert_eq!(ran, 3);
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    let (emitted, errors) = own_to_param_app::app().emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let mut gradle = Command::new("gradle");
    gradle.args(["--no-daemon", "--console=plain", "test", "--tests", "*ControllerTest"]).current_dir(&*emitted);
    if let Ok(home) = std::env::var("KOTLIN_JAVA_HOME") {
        gradle.env("JAVA_HOME", home);
    }
    let output = gradle.output()
        .expect("run gradle test");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let ran: usize = ["ProbesControllerTest", "ArticlesControllerTest", "CommentsControllerTest"]
        .iter()
        .map(|class| std::fs::read_to_string(emitted.join(format!("build/test-results/test/TEST-roundhouse.{class}.xml"))).expect("test report"))
        .map(|report| parse_testsuite_count(&report))
        .sum();
    assert_eq!(ran, 5);
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Kotlin);
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Kotlin);
    assert!(errors.is_empty(), "{errors:?}");
    let mut gradle = Command::new("gradle");
    gradle.args(["--no-daemon", "--console=plain", "test", "--tests", "*ArticleTest"]).current_dir(&*emitted);
    if let Ok(home) = std::env::var("KOTLIN_JAVA_HOME") {
        gradle.env("JAVA_HOME", home);
    }
    let output = gradle.output()
        .expect("run gradle test");
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let report = std::fs::read_to_string(emitted.join("build/test-results/test/TEST-roundhouse.ArticleTest.xml")).expect("test report");
    assert_eq!(parse_testsuite_count(&report), rows.len(), "{report}");
}
