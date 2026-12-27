//! Ruby runtime, Rails 8.1.4 oracle, and cross-target equivalence checks for
//! `insert_all!` on a CHECK-constrained table (`support/insert_all_check.rs`).

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::insert_all_check_contract as contract;
use roundhouse::project::BuildTarget;
use std::collections::BTreeMap;
use std::path::Path;

/// Every file under `root` by relative path; a directory, entry or file that
/// can't be read fails the comparison and names its path.
fn read_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.unwrap_or_else(|e| panic!("read an entry of {}: {e}", dir.display())).path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                out.insert(rel, bytes);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// `emit`'s diagnostics (`Span { file: FileId(n), start: .., end: .. }: message`)
/// without their byte offsets, as `FileId(n): message`, sorted: an edit to
/// another file can move a diagnostic's offsets but not its outcome.
fn outcomes(errors: &[String]) -> Vec<String> {
    let mut out: Vec<String> = errors
        .iter()
        .map(|e| match (e.strip_prefix("Span { file: "), e.split_once(" }: ")) {
            (Some(rest), Some((_, message))) => format!("{}: {message}", rest.split(',').next().unwrap_or(rest)),
            _ => e.clone(),
        })
        .collect();
    out.sort();
    out
}

#[test]
fn check_table_insert_all_bang_runs_on_ruby_runtime() {
    let run = contract::overlay().run_ruby(contract::DRIVER);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED, "stderr:\n{}", run.stderr);
}

#[test]
fn check_table_insert_all_bang_matches_rails_oracle() {
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r#"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping insert_all_check oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
{schema}
{model}
{service}
{driver}"#,
        schema = contract::SCHEMA,
        model = contract::MODEL,
        service = contract::SERVICE,
        driver = contract::DRIVER,
    );
    // Plain `ruby`, not `emit_and_run::ruby()`: its `-rsqlite3` preflight would
    // panic before the oracle could report a missing gem.
    let Some(out) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(out.status.success(), "stderr:\n{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), contract::EXPECTED);
}

/// On Ruby, JRuby, and Spinel, `Post.insert_all!(rows)` on a CHECK table emits
/// the exact same runtime call, signatures, and runtime files as the
/// hand-written form main already leaves to the runtime
/// (`Post.insert_all!(rows, returning: nil)`), differing only by the explicit
/// `, returning: nil` keyword argument at the call site. And on every target
/// (Ruby-family and strict), adding an unrelated scope to trigger
/// `apply_scope_lowering` emits the exact same service file as the scope-free
/// app main already accepts.
#[test]
fn check_table_insert_all_bang_emits_same_tree_as_runtime_form() {
    let make_admitted = || {
        super::emit_and_run::empty_app()
            .write("db/schema.rb", contract::SCHEMA)
            .write("app/models/post.rb", contract::MODEL)
            .write("app/services/post_bulk.rb", "class PostBulk\n  def self.run(rows)\n    Post.insert_all!(rows)\n  end\nend\n")
    };
    let make_hand_written = || {
        super::emit_and_run::empty_app()
            .write("db/schema.rb", contract::SCHEMA)
            .write("app/models/post.rb", contract::MODEL)
            .write("app/services/post_bulk.rb", "class PostBulk\n  def self.run(rows)\n    Post.insert_all!(rows, returning: nil)\n  end\nend\n")
    };

    let scrub = |tree: &mut BTreeMap<String, Vec<u8>>| {
        for bytes in tree.values_mut() {
            if let Ok(s) = std::str::from_utf8(bytes) {
                if s.contains("#<SPINEL_SOURCE>") {
                    let cleaned: String = s
                        .lines()
                        .filter(|l| !l.starts_with("#<SPINEL_SOURCE>"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    *bytes = cleaned.into_bytes();
                }
            }
        }
    };

    for target in [BuildTarget::Ruby, BuildTarget::Jruby, BuildTarget::Spinel] {
        let (dir_a, err_a) = make_admitted().emit(target);
        let (dir_b, err_b) = make_hand_written().emit(target);
        assert!(err_a.is_empty(), "{target:?} admitted errors: {err_a:#?}");
        assert!(err_b.is_empty(), "{target:?} hand_written errors: {err_b:#?}");
        let mut tree_a = read_tree(&dir_a);
        let mut tree_b = read_tree(&dir_b);
        let svc = "app/models/post_bulk.rb";
        let text_b = String::from_utf8(tree_b.get(svc).expect("post_bulk.rb").clone()).unwrap();
        tree_b.insert(svc.to_string(), text_b.replace(", returning: nil", "").into_bytes());
        scrub(&mut tree_a);
        scrub(&mut tree_b);
        assert_eq!(tree_a.keys().collect::<Vec<_>>(), tree_b.keys().collect::<Vec<_>>(), "{target:?} file list");
        for (path, bytes_a) in &tree_a {
            assert_eq!(bytes_a, &tree_b[path], "{target:?} mismatch in {path}");
        }
    }

    // Across every target and every override shape (none, model's own class
    // method, concern `class_methods`, `ApplicationRecord`, and an initializer
    // reopening the model), adding a scope on a sibling model to enter
    // `apply_scope_lowering` emits the exact same `Post`, `PostBulk`, and
    // override files as the scope-free app main already leaves to the runtime.
    let two_table_schema = r#"ActiveRecord::Schema[8.1].define do
  create_table "posts", force: :cascade do |t|
    t.string "title", null: false
    t.integer "rank", default: 0, null: false
    t.check_constraint "rank >= 0", name: "posts_rank_non_negative"
  end
  create_table "notes", force: :cascade do |t|
    t.string "body"
  end
end
"#;
    let svc_src = "class PostBulk\n  def self.run(rows)\n    Post.insert_all!(rows)\n  end\nend\n";
    let base_app_record = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";
    let concern_src = "module BulkExt\n  extend ActiveSupport::Concern\n  class_methods do\n    def insert_all!(rows)\n      42\n    end\n  end\nend\n";

    let all_targets = [
        BuildTarget::Ruby,
        BuildTarget::Jruby,
        BuildTarget::Spinel,
        BuildTarget::Rust,
        BuildTarget::Go,
        BuildTarget::Python,
        BuildTarget::Typescript,
        BuildTarget::TypescriptWorker,
        BuildTarget::Crystal,
        BuildTarget::CSharp,
        BuildTarget::Elixir,
        BuildTarget::Kotlin,
        BuildTarget::Swift,
    ];

    let cases: &[(&str, &str, &str, Option<(&str, &str)>)] = &[
        ("no_override", base_app_record, "class Post < ApplicationRecord\nend\n", None),
        (
            "own_class_method",
            base_app_record,
            "class Post < ApplicationRecord\n  def self.insert_all!(rows)\n    42\n  end\nend\n",
            None,
        ),
        (
            "concern_class_methods",
            base_app_record,
            "class Post < ApplicationRecord\n  include BulkExt\nend\n",
            Some(("app/models/concerns/bulk_ext.rb", concern_src)),
        ),
        (
            "application_record",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n  def self.insert_all!(rows)\n    42\n  end\nend\n",
            "class Post < ApplicationRecord\nend\n",
            None,
        ),
        (
            "initializer_reopen",
            base_app_record,
            "class Post < ApplicationRecord\nend\n",
            Some(("config/initializers/bulk.rb", "class Post\n  def self.insert_all!(rows)\n    42\n  end\nend\n")),
        ),
    ];

    let relevant = |mut tree: BTreeMap<String, Vec<u8>>| -> BTreeMap<String, Vec<u8>> {
        if let Some(bytes) = tree.get_mut("app/models.rb") {
            let text = String::from_utf8(bytes.clone()).unwrap();
            *bytes = text.replace("require_relative \"models/relation_scopes\"\n", "").into_bytes();
        }
        // Kotlin's runtime transpiler resolves `record.errors` vs `record.errors()`
        // in `Errors.kt` depending on whether `ActiveRecordBase` was already
        // populated by an earlier emit in the same process.
        if let Some(bytes) = tree.get_mut("src/main/kotlin/Errors.kt") {
            let text = String::from_utf8(bytes.clone()).unwrap();
            *bytes = text.replace("record.errors().joinToString", "record.errors.joinToString").into_bytes();
        }
        // `type_hints.json` aggregates every model's methods/scopes into one file;
        // strip the `Note` class entry just as `app/models/note.rb` is filtered out.
        if let Some(bytes) = tree.get_mut("type_hints.json") {
            if let Ok(mut doc) = serde_json::from_slice::<serde_json::Value>(bytes) {
                if let Some(classes) = doc.get_mut("classes").and_then(|c| c.as_object_mut()) {
                    classes.remove("Note");
                }
                if let Ok(s) = serde_json::to_string_pretty(&doc) {
                    *bytes = s.into_bytes();
                }
            }
        }
        tree.into_iter()
            .filter(|(k, _)| {
                let low = k.to_lowercase();
                !low.contains("note") && low != "app/models/relation_scopes.rb"
            })
            .collect()
    };

    for &(label, app_record, post_src, extra) in cases {
        let make_unscoped = || {
            let ov = super::emit_and_run::empty_app()
                .write("db/schema.rb", two_table_schema)
                .write("app/models/application_record.rb", app_record)
                .write("app/models/post.rb", post_src)
                .write("app/models/note.rb", "class Note < ApplicationRecord\nend\n")
                .write("app/services/post_bulk.rb", svc_src);
            match extra {
                Some((path, body)) => ov.write(path, body),
                None => ov,
            }
        };
        let make_scoped = || {
            make_unscoped().write("app/models/note.rb", "class Note < ApplicationRecord\n  scope :recent, -> { all }\nend\n")
        };

        for target in all_targets {
            let (dir_unscoped, err_u) = make_unscoped().emit(target);
            let (dir_scoped, err_s) = make_scoped().emit(target);
            if matches!(target, BuildTarget::Ruby | BuildTarget::Jruby | BuildTarget::Spinel) {
                assert!(err_u.is_empty(), "{label} {target:?} unscoped errors: {err_u:#?}");
                assert!(err_s.is_empty(), "{label} {target:?} scoped errors: {err_s:#?}");
                let svc_text = std::fs::read_to_string(dir_scoped.join("app/models/post_bulk.rb")).unwrap();
                assert!(svc_text.contains("Post.insert_all!(rows)"), "{label} {target:?}: {svc_text}");
                assert!(!svc_text.contains("_insert_row"), "{label} {target:?}: {svc_text}");
            }
            // Every target, a strict one's refusals included: the scope
            // neither adds nor drops a diagnostic.
            assert_eq!(outcomes(&err_s), outcomes(&err_u), "{label} {target:?} diagnostics");
            let mut tree_u = read_tree(&dir_unscoped);
            let mut tree_s = read_tree(&dir_scoped);
            scrub(&mut tree_u);
            scrub(&mut tree_s);
            let rel_u = relevant(tree_u);
            let rel_s = relevant(tree_s);
            assert_eq!(rel_s.keys().collect::<Vec<_>>(), rel_u.keys().collect::<Vec<_>>(), "{label} {target:?} file list");
            for (path, bytes_s) in &rel_s {
                assert_eq!(bytes_s, &rel_u[path], "{label} {target:?} mismatch in {path}");
            }
        }
    }
}

/// `--target futamura` decides which GET routes move from Rails to the lowered
/// app from its inner Ruby emit (`project::futamura_whole_route`). Keeping
/// main's refusal inside `FUTAMURA_BOX` leaves every route touching a CHECK
/// table's `insert_all!` (directly or through a model class method) on Rails,
/// while `--target ruby`, `jruby`, and `spinel` still admit the call.
#[test]
fn futamura_route_table_keeps_main_routes_for_check_insert_all_bang() {
    use std::process::Command;

    let write_files = |root: &Path, files: &[(&str, &str)]| {
        for &(rel, body) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
        }
    };

    let base_files: &[(&str, &str)] = &[
        (
            "config/application.rb",
            "module BulkApp\n  class Application < Rails::Application\n    config.load_defaults 8.1\n  end\nend\n",
        ),
        (
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define do\n\
               create_table \"posts\", force: :cascade do |t|\n\
                 t.string \"title\", null: false\n\
                 t.integer \"rank\", default: 0, null: false\n\
                 t.check_constraint \"rank >= 0\", name: \"posts_rank_non_negative\"\n\
               end\n\
             end\n",
        ),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n"),
        (
            "app/models/post.rb",
            "class Post < ApplicationRecord\n\
               scope :recent, -> { all }\n\
               def self.bulk_load(rows)\n\
                 Post.insert_all!(rows)\n\
               end\n\
             end\n",
        ),
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
        (
            "app/controllers/posts_controller.rb",
            "class PostsController < ApplicationController\n\
               def index\n\
                 render plain: Post.count.to_s\n\
               end\n\
               def direct\n\
                 Post.insert_all!([{ title: \"a\", rank: 1 }])\n\
                 render plain: \"ok\"\n\
               end\n\
               def via_model\n\
                 Post.bulk_load([{ title: \"b\", rank: 2 }])\n\
                 render plain: \"ok\"\n\
               end\n\
             end\n",
        ),
    ];

    let work = std::env::temp_dir().join(format!("roundhouse-futamura-insert-all-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);

    // App 1: only PostsController routes (GET index + direct/via_model).
    // Main leaves every route on Rails and emits no futamura_routes.rb.
    let app_posts = work.join("app_posts");
    let out_posts = work.join("out_posts");
    write_files(&app_posts, base_files);
    write_files(
        &app_posts,
        &[(
            "config/routes.rb",
            "Rails.application.routes.draw do\n\
               get \"/posts\", to: \"posts#index\"\n\
               post \"/posts/direct\", to: \"posts#direct\"\n\
               post \"/posts/via_model\", to: \"posts#via_model\"\n\
             end\n",
        )],
    );
    let run_posts = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "futamura", "-o"])
        .arg(&out_posts)
        .arg(&app_posts)
        .output()
        .unwrap();
    assert!(run_posts.status.success(), "{}", String::from_utf8_lossy(&run_posts.stderr));
    assert!(
        !out_posts.join("config/initializers/futamura_routes.rb").exists(),
        "posts#index must stay on Rails:\n{}",
        String::from_utf8_lossy(&run_posts.stderr),
    );
    assert!(!out_posts.join("vendor/futamura").exists());

    // App 2: add an unrelated clean GET /health route so futamura_routes.rb IS
    // written, and also expose direct/via_model on GET. Only health#show may
    // move to the lowered app; posts#index, posts#direct, and posts#via_model
    // stay on Rails.
    let app_mixed = work.join("app_mixed");
    let out_mixed = work.join("out_mixed");
    write_files(&app_mixed, base_files);
    write_files(
        &app_mixed,
        &[
            (
                "config/routes.rb",
                "Rails.application.routes.draw do\n\
                   get \"/health\", to: \"health#show\"\n\
                   get \"/posts\", to: \"posts#index\"\n\
                   get \"/posts/direct\", to: \"posts#direct\"\n\
                   get \"/posts/via_model\", to: \"posts#via_model\"\n\
                   post \"/posts/direct\", to: \"posts#direct\"\n\
                   post \"/posts/via_model\", to: \"posts#via_model\"\n\
                 end\n",
            ),
            (
                "app/controllers/health_controller.rb",
                "class HealthController < ApplicationController\n  def show\n    render plain: \"ok\"\n  end\nend\n",
            ),
        ],
    );
    let run_mixed = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "futamura", "-o"])
        .arg(&out_mixed)
        .arg(&app_mixed)
        .output()
        .unwrap();
    assert!(run_mixed.status.success(), "{}", String::from_utf8_lossy(&run_mixed.stderr));
    let routes_init = std::fs::read_to_string(out_mixed.join("config/initializers/futamura_routes.rb"))
        .expect("futamura_routes.rb for health#show");
    assert!(routes_init.contains("health#show"), "{routes_init}");
    for kept_on_rails in ["posts#index", "posts#direct", "posts#via_model"] {
        assert!(!routes_init.contains(kept_on_rails), "{kept_on_rails} moved off Rails:\n{routes_init}");
    }

    // The exact same app still compiles cleanly on Ruby, JRuby, and Spinel
    // with `Post.insert_all!` kept for the runtime.
    for target in ["ruby", "jruby", "spinel"] {
        let out_t = work.join(format!("out_{target}"));
        let run_t = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", target, "-o"])
            .arg(&out_t)
            .arg(&app_mixed)
            .output()
            .unwrap();
        assert!(run_t.status.success(), "{target}:\n{}", String::from_utf8_lossy(&run_t.stderr));
        let ctrl = std::fs::read_to_string(out_t.join("app/controllers/posts_controller.rb")).unwrap();
        let model: String = std::fs::read_to_string(out_t.join("app/models/post.rb"))
            .unwrap()
            .lines()
            .filter(|l| !l.starts_with("#<SPINEL_SOURCE>"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(ctrl.contains("Post.insert_all!(") && !ctrl.contains("_insert_row"), "{target} ctrl:\n{ctrl}");
        assert!(
            model.contains("def self.bulk_load(rows)\n    Post.insert_all!(rows)\n  end"),
            "{target} model:\n{model}",
        );
    }

    let _ = std::fs::remove_dir_all(&work);
}
