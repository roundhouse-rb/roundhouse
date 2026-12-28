//! `--audit` lists the calls in the app's own code that the emitted Ruby cannot answer, and changes nothing else: the
//! run still succeeds, and without the flag prints the count alone.

#[path = "support/scratch.rs"]
#[allow(dead_code)]
mod scratch;

use std::path::PathBuf;
use std::process::{Command, Output};

/// Emit an app whose `Plain.shout` takes one argument and is given two.
fn transpile(args: &[&str]) -> Output {
    transpile_with(args, &[]).0
}

/// The same app with these files as well, and the directory its tree is in.
fn transpile_with(args: &[&str], files: &[(&str, &str)]) -> (Output, PathBuf) {
    let dir = scratch::dir("audit-flag");
    let app = dir.join("app");
    let write = |path: &str, text: &str| {
        let path = app.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("config/routes.rb", "Rails.application.routes.draw do\nend\n");
    write("db/schema.rb", "ActiveRecord::Schema[8.0].define(version: 1) do\nend\n");
    write("app/models/plain.rb", "module Plain\n  def self.shout(text)\n    text.upcase\n  end\nend\n");
    write("app/models/caller.rb", "class Caller\n  def run\n    Plain.shout(\"a\", \"b\")\n  end\nend\n");
    for (path, text) in files {
        write(path, text);
    }
    let out = dir.join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(args)
        .arg(&app)
        .arg("-o")
        .arg(&out)
        .env_remove("ROUNDHOUSE_AUDIT")
        .output()
        .expect("run roundhouse");
    (output, out)
}

/// The audit of an app with one model on this database, which calls a method no file defines, and the emitted model.
fn audit_a_model_on(adapter: &str) -> (String, String) {
    let (output, out) = transpile_with(
        &["--target", "ruby", "--audit", "--allow-unsupported"],
        &[
            ("config/database.yml", &format!("test:\n  adapter: {adapter}\n  database: audit_flag\n")),
            (
                "db/schema.rb",
                "ActiveRecord::Schema[8.0].define(version: 1) do\n  create_table :widgets do |t|\n    t.string :name, null: false\n    \
                 t.string :note\n    t.integer :size, null: false\n    t.integer :weight\n    t.boolean :sold, null: false\n    \
                 t.boolean :kept\n  end\nend\n",
            ),
            ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
            ("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n"),
            ("app/models/caller.rb", "class Caller\n  def run\n    Plain.whisper(\"a\")\n  end\nend\n"),
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    (stderr, std::fs::read_to_string(out.join("app/models/widget.rb")).expect("the emitted model"))
}

#[test]
fn the_flag_lists_the_calls_and_the_run_succeeds() {
    let out = transpile(&["--target", "ruby", "--audit"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("caller.rb:3:5: warning[send_dispatch_failed]: `Plain.shout` is given 2 arguments, but the emitted `shout` takes 1"), "{stderr}");
    assert!(stderr.contains("audit: 1 call(s)"), "{stderr}");
}

#[test]
fn without_the_flag_only_the_count_is_printed() {
    let out = transpile(&["--target", "ruby"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(!stderr.contains("Plain.shout"), "{stderr}");
    assert!(stderr.contains("audit: 1 call(s)") && stderr.contains("rerun with --audit"), "{stderr}");
}

#[test]
fn a_target_that_writes_no_ruby_refuses_the_flag() {
    let out = transpile(&["--target", "rust", "--audit"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--audit is only meaningful with --target ruby, jruby or spinel"));
}

/// The PostgreSQL `Db` hands out no row to read cells from (`_current_row` in runtime/spinel/db_pg.rb), so a model there
/// has no reader of one, whose `Db._row_*` calls that `Db` does not define.
#[test]
fn a_model_on_postgresql_has_no_row_reader_to_report() {
    let (stderr, model) = audit_a_model_on("postgresql");
    assert!(stderr.contains("`Plain.whisper` is called, but the emitted Ruby defines no such method"), "{stderr}");
    assert!(stderr.contains("audit: 1 call(s)"), "{stderr}");
    assert!(!model.contains("Db._row_") && !model.contains("_current_row") && !model.contains("_from_stmt_fallback"), "{model}");
    assert!(model.contains("def self.from_stmt(stmt)") && model.contains("Db.column_text_opt(stmt, 2)"), "{model}");
    // What `Relation#load_records` asks before it loads a partial select as one batch.
    assert!(model.contains("def self._rh_hydrate_specs"), "{model}");
}

#[test]
fn a_model_on_sqlite_keeps_its_row_reader() {
    let (stderr, model) = audit_a_model_on("sqlite3");
    assert!(stderr.contains("`Plain.whisper` is called") && stderr.contains("audit: 1 call(s)"), "{stderr}");
    assert!(model.contains("row = ::Db._current_row(stmt)") && model.contains("::Db._row_text_opt(__v)"), "{model}");
}
