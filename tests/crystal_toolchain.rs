//! Crystal toolchain integration test — Phase 1 forcing function.
//!
//! Generates the emitted Crystal project for tiny-blog into a scratch
//! directory and runs `crystal build --no-codegen` against it. The
//! `--no-codegen` flag performs parsing + semantic analysis + type
//! checking without producing a binary, which is the Crystal
//! equivalent of `cargo check` — fast enough to be useful in a
//! test, and catches the same class of emit bugs.
//!
//! Marked `#[ignore]` so the default `cargo test` run stays fast.
//! Run explicitly:
//!
//!     cargo test --test crystal_toolchain -- --ignored --nocapture

#[path = "support/scratch.rs"]
mod scratch;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/i18n_locales_app.rs"]
#[allow(dead_code)]
mod i18n_locales_app;
#[path = "support/record_slice_app.rs"]
#[allow(dead_code)]
mod record_slice_app;
#[path = "support/ts_controller_ivars.rs"]
#[allow(dead_code)]
mod ts_controller_ivars;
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
#[path = "support/nilable_string_view.rs"]
#[allow(dead_code)]
mod nilable_string_view;
#[path = "support/each_receiver_once.rs"]
#[allow(dead_code)]
mod each_receiver_once;
#[path = "support/join_nil.rs"]
#[allow(dead_code)]
mod join_nil;
#[path = "support/link_to_if_escape.rs"]
#[allow(dead_code)]
mod link_to_if_escape;
#[path = "support/block_control_flow.rs"]
#[allow(dead_code)]
mod block_control_flow;
#[path = "support/pluralize_escape.rs"]
#[allow(dead_code)]
mod pluralize_escape;

use roundhouse::emit::crystal;
use roundhouse::ingest::ingest_app;

fn scratch_dir(fixture: &str) -> PathBuf {
    scratch::dir(&format!("roundhouse-crystal-check-{fixture}"))
}

fn generate_project(fixture_path: &Path, out: &Path) {
    std::fs::create_dir_all(out).expect("create scratch");

    let mut app = ingest_app(fixture_path).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let files = crystal::emit(&app);

    for file in &files {
        let path = out.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&path, &file.content).expect("write emitted file");
    }
}

fn shards_install(scratch: &Path) {
    // Per-test shards cache — the global ~/.cache/shards/ races on
    // git index.lock files when multiple installs run in parallel.
    let install = Command::new("shards")
        .arg("install")
        .current_dir(scratch)
        .env("SHARDS_CACHE_PATH", scratch.join(".shards-cache"))
        .output()
        .expect("run shards install");
    assert!(
        install.status.success(),
        "shards install failed at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr),
    );
}

fn run_crystal_build(scratch: &Path) -> std::process::Output {
    shards_install(scratch);
    Command::new("crystal")
        .arg("build")
        .arg("--no-codegen")
        .arg("src/app.cr")
        .current_dir(scratch)
        // Per-test build cache dir — Crystal's global ~/.cache/crystal
        // races when multiple parallel compiles touch overlapping
        // cache keys.
        .env("CRYSTAL_CACHE_DIR", scratch.join(".crystal-cache"))
        .output()
        .expect("run crystal build")
}

fn assert_crystal_passes(fixture: &str, scratch: &Path) {
    let output = run_crystal_build(scratch);
    assert!(
        output.status.success(),
        "crystal build --no-codegen failed on emitted {fixture} at {}:\n\
         \n=== stdout ===\n{}\n\
         \n=== stderr ===\n{}",
        scratch.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore]
fn tiny_blog_crystal_build_passes() {
    let fixture = Path::new("fixtures/tiny-blog");
    let scratch = scratch_dir("tiny-blog");
    generate_project(fixture, &scratch);
    assert_crystal_passes("tiny-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_crystal_build_passes() {
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-build");
    generate_project(fixture, &scratch);
    assert_crystal_passes("real-blog", &scratch);
}

#[test]
#[ignore]
fn real_blog_crystal_spec_passes() {
    // Phase 2 forcing function: emit real-blog, run `crystal spec`
    // against the generated project, assert zero failures. A subset
    // of tests are marked `pending` because they need persistence
    // runtime (Phase 3); the rest should pass.
    let fixture = roundhouse::fixtures::real_blog();
    let scratch = scratch_dir("real-blog-spec");
    generate_project(fixture, &scratch);
    shards_install(&scratch);

    let output = Command::new("crystal")
        .arg("spec")
        .arg("--no-color")
        .current_dir(&scratch)
        .env("CRYSTAL_CACHE_DIR", scratch.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");

    assert!(
        output.status.success(),
        "crystal spec failed on emitted real-blog at {}:\n\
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
    // The answers `emit_and_run::i18n_locales` checks on CRuby.
    let (emitted, errors) = i18n_locales_app::probe_app()
        .edit("app/models/article.rb", i18n_locales_app::IN_LOCALE, "")
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        r##"require "./src/app"
def expect(what, got, want)
  raise "#{what}: #{got.inspect}" unless got == want
end
expect("lookups", Article.lookups, ["Hello", "Hi <x>", "1 item", "2 items", "Translation missing: en.probe.nope", "Cześć", "fallback 3", "en"])
expect("polish", Article.polish, ["1 rzecz", "5 rzeczy", "English only", "Cześć", "Translation missing: pl.probe.nope", "Cześć", "Hi Ola", "pl"])
expect("restored", I18n.locale.to_s, "en")
expect("named", [Article.named("pl"), Article.named(:en), Article.named(nil)], ["Cześć", "Hello", "Hello"])
expect("dynamic", [Article.probe_key("greet"), Article.only_key("xx")], ["Hello", "Translation missing: en.probe.only_xx"])
begin
  Article.named("de")
  raise "no raise"
rescue e : I18n::InvalidLocale
  expect("named de", e.message, "\"de\" is not a valid locale")
end
puts "locales passed"
"##,
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && stdout.contains("locales passed"), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
}

/// Every pooled production connection answers as Rails' SQLite adapter configures
/// its own (`DEFAULT_PRAGMAS`): WAL journal, `synchronous` NORMAL. SQLite's
/// defaults (a rollback journal, FULL) cost every committed write an fsync of the
/// database and one of its journal.
#[test]
#[ignore]
fn real_blog_production_db_opens_in_wal_with_synchronous_normal() {
    let (emitted, errors) =
        emit_and_run::real_blog().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("pragma_probe.cr"),
        r##"require "./src/app"
path = "storage/pragma_probe.sqlite3"
["", "-wal", "-shm", "-journal"].each { |s| File.delete(path + s) if File.exists?(path + s) }
# The file a server boots on: it exists already, in the rollback journal, with its tables (so the
# opener skips the schema), and the opener alone can turn it to WAL.
DB.open("sqlite3://#{path}") { |seed| seed.exec "CREATE TABLE seeded (id INTEGER PRIMARY KEY)" }
Roundhouse::Db.open_production_db(path, "")
db = Roundhouse::Db.conn
def pragmas(c)
  {c.scalar("PRAGMA journal_mode").to_s, c.scalar("PRAGMA synchronous").as(Int64)}
end
# A nested checkout holds each connection while it takes the next: three connections answer.
seen = db.using_connection { |a| db.using_connection { |b| db.using_connection { |c| [pragmas(a), pragmas(b), pragmas(c)] } } }
raise "journal_mode/synchronous: #{seen.inspect}" unless seen == [{"wal", 1_i64}] * 3
puts "pragmas passed"
"##,
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "pragma_probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(
        run.status.success() && stdout.contains("pragmas passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
#[ignore]
fn real_blog_record_slice_runs() {
    // The answers `emit_and_run::record_slice` checks on CRuby.
    let (emitted, errors) = record_slice_app::probe_app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        r##"require "./src/app"
def expect(what, got, want)
  raise "#{what}: #{got.inspect}" unless got == want
end
expect("sliced", Article.sliced, ["2", "Sliced", "7", "1", "Other", "3", "Bound", "5", "4", "A comment body."])
puts "slice passed"
"##,
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && stdout.contains("slice passed"), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
#[ignore]
fn controller_ivars_named_like_base_state_compile() {
    // An app controller's `@status`, `@location` and `@headers` (its own,
    // ApplicationController's and a concern's) compile next to the runtime
    // base's members of those names (#1625).
    let (emitted, errors) = ts_controller_ivars::overlay().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    assert_crystal_passes("an app controller with ivars named like the base's state", &emitted);
}

#[test]
#[ignore]
fn controller_ivars_named_like_base_state_render() {
    // The same three names, all set by the controller that renders, show
    // on the page, and the response is as Rails leaves it: 200, no
    // Location (#1625). Set in ApplicationController instead, `@location`
    // reaches the view call unnarrowed, whatever its name.
    let (emitted, errors) = ts_controller_ivars::overlay()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .edit("app/controllers/probes_controller.rb", "@status = \"app status\"", "@status = \"app status\"\n    @location = \"app location\"")
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs [c.status, c.location, c.body].inspect\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let want = format!("[200, nil, {}]", serde_json::to_string(ts_controller_ivars::BODY).unwrap());
    assert!(run.status.success() && stdout.trim() == want, "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
#[ignore]
fn controller_ivars_named_like_base_state_compile_without_application_controller() {
    // No app ApplicationController: the emit synthesizes one under
    // ActionController::Base, and the controller's `@status`/`@headers`
    // still compile next to the base's members (#1625).
    let (emitted, errors) = ts_controller_ivars::overlay()
        .remove("app/controllers/application_controller.rb")
        .write("app/views/probes/show.html.erb", &ts_controller_ivars::SHOW.replace("<p><%= @location %></p>\n", ""))
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    assert_crystal_passes("an app with no ApplicationController and ivars named like the base's state", &emitted);
}

#[test]
#[ignore]
fn content_tag_blocks_render() {
    // `content_tag … do … end` with options: they reach
    // `content_tag_html` as its trailing Hash (Crystal takes no
    // keyword into a positional `opts`), and a literal `class:` Array is
    // space-joined, as Rails 8.1.4 renders it (#1771).
    let (emitted, errors) = emit_and_run::real_blog()
        .write("app/controllers/probes_controller.rb", "class ProbesController < ApplicationController\n  def show\n  end\nend\n")
        .write(
            "app/views/probes/show.html.erb",
            concat!(
                "<%= content_tag :section, class: \"boxed\" do %>inside<% end %>\n",
                "<%= content_tag :div, class: [\"btn\", \"primary\"] do %>blk<% end %>\n",
            ),
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/probe\", to: \"probes#show\"\n")
        .emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs c.body\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{stdout}\n{stderr}");
    for want in [r#"<section class="boxed">inside</section>"#, r#"<div class="btn primary">blk</div>"#] {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
}

/// `GET /probe` rendered by `crystal run`: whether it ran, and its
/// stdout and stderr.
fn render_probe(app: emit_and_run::Overlay) -> (bool, String, String) {
    let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs c.body\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    (run.status.success(), String::from_utf8_lossy(&run.stdout).into_owned(), String::from_utf8_lossy(&run.stderr).into_owned())
}

/// A non-block `content_tag` with options reaches the runtime's
/// `content_tag`, which escapes the content and the attribute values and
/// names, as Rails 8.1.4 renders them (#1780).
#[test]
#[ignore]
fn content_tag_with_options_renders() {
    let (ok, stdout, stderr) = render_probe(content_tag_options::app(content_tag_options::VIEW));
    assert!(ok, "{stdout}\n{stderr}");
    for want in content_tag_options::RENDERS {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
}

/// A name that is no HTML5 tag name is refused by the runtime's
/// `content_tag_name`, as Rails raises `Invalid HTML5 tag name`.
#[test]
#[ignore]
fn content_tag_with_a_bad_dynamic_name_raises() {
    let view = "<% n = \"p onclick=x\" %><%= content_tag n, \"y\" %>\n";
    let (ok, stdout, stderr) = render_probe(content_tag_options::app(view));
    assert!(!ok && stderr.contains("Invalid HTML5 tag name"), "{stdout}\n{stderr}");
    assert!(!stdout.contains("onclick"), "{stdout}");
}

/// `link_to_if`'s label is escaped in both branches, as Rails 8.1.4
/// renders it.
#[test]
#[ignore]
fn link_to_if_escapes_its_label() {
    let (emitted, errors) = link_to_if_escape::app_with_truncate().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs c.body\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
    for want in link_to_if_escape::RENDERS.iter().chain([&link_to_if_escape::TRUNCATE_RENDERS]) {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
    for absent in link_to_if_escape::ABSENT.iter().chain([&link_to_if_escape::TRUNCATE_ABSENT]) {
        assert!(!stdout.contains(absent), "unexpected {absent} in\n{stdout}");
    }
}

/// #1774: a block helper whose template body starts with control flow
/// renders its markup, as Rails 8.1.4 does.
#[test]
#[ignore]
fn a_block_starting_with_control_flow_renders() {
    let (emitted, errors) = block_control_flow::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs c.body\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
    for want in block_control_flow::RENDERS {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
}

/// `pluralize`'s String is escaped in a template, as Rails 8.1.4 escapes
/// it, and a `link_to` or `button_to` label made of one is escaped once.
#[test]
#[ignore]
fn pluralize_in_a_template_is_escaped() {
    let (emitted, errors) = pluralize_escape::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    std::fs::write(
        emitted.join("probe.cr"),
        "require \"./src/app\"\nc = ProbesController.new\nc.request_method = \"GET\"\nc.process_action(:show)\nputs c.body\n",
    )
    .unwrap();
    let run = Command::new("crystal")
        .args(["run", "probe.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal");
    let stdout = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&run.stderr));
    for want in pluralize_escape::RENDERS {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
    for absent in pluralize_escape::ABSENT {
        assert!(!stdout.contains(absent), "unexpected {absent} in\n{stdout}");
    }
}

/// #1862: `link_to_if` / `link_to_unless` evaluate the url when no link
/// is made, and the generated view still builds and renders as Rails
/// (`link_to_if_eval_order::STRICT_VIEW`): the page rendered by the built app.
#[test]
#[ignore]
fn link_to_if_evaluates_its_url_and_renders() {
    let (ok, stdout, stderr) = render_probe(content_tag_options::app_rendering(link_to_if_eval_order::STRICT_VIEW, link_to_if_eval_order::STRICT_RENDERS));
    assert!(ok, "{stdout}\n{stderr}");
    for want in link_to_if_eval_order::STRICT_RENDERS {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1861: `simple_format` with `sanitize: false` renders as Rails 8.1.4
/// does, multibyte texts included (`simple_format::VIEW`): the page rendered by the built app.
#[test]
#[ignore]
fn simple_format_renders() {
    let (ok, stdout, stderr) = render_probe(content_tag_options::app_rendering(simple_format::VIEW, simple_format::RENDERS));
    assert!(ok, "{stdout}\n{stderr}");
    for want in simple_format::RENDERS {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1865: `link_to` with a url the template computes renders as Rails
/// 8.1.4 does (`link_to_computed_url::VIEW`).
#[test]
#[ignore]
fn link_to_computed_url_renders() {
    let (ok, stdout, stderr) = render_probe(content_tag_options::app_rendering(link_to_computed_url::VIEW, link_to_computed_url::RENDERS));
    assert!(ok, "{stdout}\n{stderr}");
    for want in link_to_computed_url::RENDERS {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1890: a record handed to a route helper inside an output
/// expression renders as Rails 8.1.4 does
/// (`nested_route_helper_record::VIEW`).
#[test]
#[ignore]
fn nested_route_helper_record_renders() {
    let (app, renders) = nested_route_helper_record::strict_app();
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// A template local assigned from the ivar of its own name renders as
/// Rails 8.1.4 does (`ivar_named_local::VIEW`).
#[test]
#[ignore]
fn ivar_named_local_renders() {
    let (app, renders) = (ivar_named_local::strict_app(), ivar_named_local::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1909: a record as an `if` condition renders as Rails 8.1.4 does
/// (`record_if_condition::VIEW`).
#[test]
#[ignore]
fn record_if_condition_renders() {
    let (app, renders) = (record_if_condition::strict_app(), record_if_condition::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1898: a record in a local the template assigns, handed to
/// `link_to`'s url helper, renders as Rails 8.1.4 does
/// (`link_to_template_local::VIEW`).
#[test]
#[ignore]
fn link_to_template_local_renders() {
    let (app, renders) = (link_to_template_local::strict_app(), link_to_template_local::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1910: a block with no parameter renders as Rails 8.1.4 does
/// (`each_no_param::VIEW`).
#[test]
#[ignore]
fn each_no_param_renders() {
    let (app, renders) = (each_no_param::strict_app(), each_no_param::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// An empty `map` block maps each element to nil, as Rails 8.1.4
/// does (`each_no_param::EMPTY_MAP_VIEW`).
#[test]
#[ignore]
fn each_no_param_empty_map_renders() {
    let (app, renders) = (each_no_param::strict_empty_map_app(), each_no_param::EMPTY_MAP_RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1921: an `unless` with no `else` in a view renders as Rails 8.1.4
/// does (`view_unless_no_else::VIEW`).
#[test]
#[ignore]
fn view_unless_no_else_renders() {
    let (app, renders) = (view_unless_no_else::strict_app(), view_unless_no_else::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1937: a view reading a nullable string column with `==`, `!=`,
/// `empty?` and `length` renders as Rails 8.1.4 does
/// (`nilable_string_view::VIEW`).
#[test]
#[ignore]
fn nilable_string_view_renders() {
    let (app, renders) = (nilable_string_view::strict_app(), nilable_string_view::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1937: `==` and `!=` on a nullable string column evaluate each
/// operand once, left then right, as Rails 8.1.4 does
/// (`nilable_string_view::EFFECT_VIEW`, title present).
#[test]
#[ignore]
fn nilable_string_view_effect_renders() {
    let (app, renders) = (nilable_string_view::strict_effect_app(), nilable_string_view::EFFECT_RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1937: with the column nil, `==` and `!=` render as Rails 8.1.4
/// does (`nilable_string_view::NIL_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_renders() {
    let (app, renders) = (nilable_string_view::strict_nil_app(), nilable_string_view::NIL_RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1937: the same operands with a nil title: the right operand still
/// runs, as in Rails 8.1.4 (`nilable_string_view::EFFECT_VIEW`).
#[test]
#[ignore]
fn nilable_string_view_nil_effect_renders() {
    let (app, renders) = (nilable_string_view::strict_nil_effect_app(), nilable_string_view::NIL_EFFECT_RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1946: `each` runs a receiver with an effect once, as Rails 8.1.4
/// does (`each_receiver_once::VIEW`).
#[test]
#[ignore]
fn each_receiver_once_renders() {
    let (app, renders) = (each_receiver_once::strict_app(), each_receiver_once::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1949: `join` reads a nil element as an empty string, as Rails 8.1.4
/// does (`join_nil::VIEW`).
#[test]
#[ignore]
fn join_nil_renders() {
    let (app, renders) = (join_nil::strict_app(), join_nil::RENDERS.to_vec());
    let (ok, stdout, stderr) = render_probe(app);
    assert!(ok, "{stdout}\n{stderr}");
    for want in &renders {
        assert!(stdout.contains(want), "expected {want:?} in\n{stdout}");
    }
}

/// #1935: a local assigned in a condition is kept, tested as Ruby does and read after the `if` (`condition_assign`).
#[test]
#[ignore]
fn condition_assignments_render() {
    let view = [condition_assign::RECORD_VIEW, condition_assign::NILABLE_VIEW].concat();
    let (ok, stdout, stderr) = render_probe(condition_assign::app(&view, &[]));
    assert!(ok, "{stdout}\n{stderr}");
    for want in condition_assign::RECORD_RENDERS.iter().chain(condition_assign::NILABLE_RENDERS) {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
}

/// #1792: a `class:` Array with pieces known only at render time renders as Rails 8.1.4 does (`class_lists`).
#[test]
#[ignore]
fn class_lists_render() {
    let (ok, stdout, stderr) = render_probe(class_lists::app());
    assert!(ok, "{stdout}\n{stderr}");
    for want in class_lists::RENDERS {
        assert!(stdout.contains(want), "expected {want} in\n{stdout}");
    }
}

/// #1681: an app helper called from a template and a layout renders as Rails
/// 8.1.4 does (`app_helpers_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_app_helpers_render() {
    let (emitted, errors) = app_helpers_app::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    let output = Command::new("crystal")
        .args(["spec", "--no-color", "spec/probes_controller_spec.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("1 examples, 0 failures, 0 errors"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1671: a record time's `iso8601`, bare, in the tag builder, in `time_tag`
/// and in a helper, is Rails' text (`record_time_iso8601_app::RENDERS`).
#[test]
#[ignore]
fn real_blog_record_time_iso8601_renders() {
    let (emitted, errors) = record_time_iso8601_app::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    let output = Command::new("crystal")
        .args(["spec", "--no-color", "spec/articles_controller_spec.cr"])
        .current_dir(&emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("1 examples, 0 failures, 0 errors"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #938: `&.` on a receiver that is no plain read, and a write through one, answer as Rails 8.1.4 does (`safe_navigation_app`).
#[test]
#[ignore]
fn real_blog_safe_navigation_runs() {
    for app in [safe_navigation_app::app(), safe_navigation_app::writes_app()] {
        let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Crystal);
        assert!(errors.is_empty(), "{errors:?}");
        shards_install(&emitted);
        let output = Command::new("crystal")
            .args(["spec", "--no-color", "spec/article_spec.cr"])
            .current_dir(&*emitted)
            .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
            .output()
            .expect("run crystal spec");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("2 examples, 0 failures, 0 errors, 0 pending"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    }
}

/// #1707: the Active Storage tables alone bring no model a target cannot build (`active_storage_tables_app`).
#[test]
#[ignore]
fn real_blog_active_storage_tables_run() {
    let (emitted, errors) = active_storage_tables_app::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    let output = Command::new("crystal")
        .args(["spec", "--no-color", "spec/article_spec.cr"])
        .current_dir(&*emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("2 examples, 0 failures, 0 errors, 0 pending"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #1908: the methods of the modules a model includes answer on it as Rails 8.1.4's do (`module_methods_app`).
#[test]
#[ignore]
fn real_blog_module_methods_run() {
    for app in [module_methods_app::app(), module_methods_app::inherited_super_app()] {
        let (emitted, errors) = app.emit(roundhouse::project::BuildTarget::Crystal);
        assert!(errors.is_empty(), "{errors:?}");
        shards_install(&emitted);
        let output = Command::new("crystal")
            .args(["spec", "--no-color"])
            .current_dir(&*emitted)
            .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
            .output()
            .expect("run crystal spec");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains(" 0 failures, 0 errors, 0 pending"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    }
}

/// #1907: every URL of a model that writes its own `to_param` is Rails 8.1.4's (`own_to_param_app`).
#[test]
#[ignore]
fn real_blog_own_to_param_runs() {
    let (emitted, errors) = own_to_param_app::app().emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    let output = Command::new("crystal")
        .args(["spec", "--no-color"])
        .current_dir(&*emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains(" 0 failures, 0 errors, 0 pending"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}

/// #604, #602: a core Array, Hash, String or Integer call answers as Ruby's does (`core_calls_app`).
#[test]
#[ignore]
fn real_blog_core_calls_run() {
    let rows = core_calls_app::rows(roundhouse::project::BuildTarget::Crystal);
    let (emitted, errors) = core_calls_app::app(&rows).emit(roundhouse::project::BuildTarget::Crystal);
    assert!(errors.is_empty(), "{errors:?}");
    shards_install(&emitted);
    let output = Command::new("crystal")
        .args(["spec", "--no-color", "spec/article_spec.cr"])
        .current_dir(&*emitted)
        .env("CRYSTAL_CACHE_DIR", emitted.join(".crystal-cache"))
        .output()
        .expect("run crystal spec");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains(&format!("{} examples, 0 failures, 0 errors, 0 pending", rows.len())), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}
