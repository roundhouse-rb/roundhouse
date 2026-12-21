//! `--audit` lists the calls in the app's own code that the emitted Ruby cannot answer, and changes nothing else: the
//! run still succeeds, and without the flag prints the count alone.

#[path = "support/scratch.rs"]
#[allow(dead_code)]
mod scratch;

use std::process::{Command, Output};

/// Emit an app whose `Plain.shout` takes one argument and is given two.
fn transpile(args: &[&str]) -> Output {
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
    Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(args)
        .arg(&app)
        .arg("-o")
        .arg(dir.join("out"))
        .env_remove("ROUNDHOUSE_AUDIT")
        .output()
        .expect("run roundhouse")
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
