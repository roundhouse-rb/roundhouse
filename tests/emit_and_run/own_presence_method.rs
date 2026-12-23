//! A class's own `presence(str)` helper is the method that answers a bare
//! `presence(path)` call, not ActiveSupport's `Object#presence` on `self`.
//! Read as ActiveSupport's, the value typed as the class (or nil), and a
//! String method on it (`p && p.include?("://")`) was refused as Module's
//! `include?`. A Ruby gem's form handlers did this six times.

use super::emit_and_run;

const LINKS: &str = r#"class Links
  def safe_back(path)
    p = presence(path)
    return "/" unless p && p.start_with?("/")
    return "/" if p.include?("://") || p.start_with?("//")

    p
  end

  private

  def presence(str)
    s = str.to_s.strip
    s.empty? ? nil : s
  end
end
"#;

#[test]
fn a_class_s_own_presence_answers_its_bare_call() {
    emit_and_run::real_blog()
        .write("app/models/links.rb", LINKS)
        .run_ruby(
            "l = Links.new\ngot = [l.safe_back(\" /a \"), l.safe_back(\"http://x\"), l.safe_back(\"/b://c\"), l.safe_back(\"\"), l.safe_back(nil)]\nraise got.inspect unless got == [\"/a\", \"/\", \"/\", \"/\", \"/\"]\nputs \"own presence passed\"\n",
        )
        .assert_passes();
}

/// A module's `presence(str)` called on the module, through a method that
/// hands its value back, is the module's too: the value is a String or
/// nil, not the module. ActiveSupport's `presence` takes no argument, so a
/// call given one is never it. `--audit` read `origin(task)&.downcase` as
/// `Coercion#downcase`.
#[test]
fn a_module_s_presence_given_an_argument_is_the_module_s() {
    let dir = super::scratch::dir("own-presence-audit");
    let app = dir.join("app");
    for (path, text) in [
        ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
        ("db/schema.rb", "ActiveRecord::Schema[8.0].define(version: 1) do\nend\n"),
        ("app/models/coercion.rb", "module Coercion\n  module_function\n\n  def presence(str)\n    s = str.to_s.strip\n    s.empty? ? nil : s\n  end\nend\n"),
        ("app/models/origin.rb", "class Origin\n  def run(task) = origin(task)&.downcase\n\n  def origin(task) = Coercion.presence(task.payload[\"origin\"])\nend\n"),
    ] {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "ruby", "--audit"])
        .arg(&app)
        .arg("-o")
        .arg(dir.join("out"))
        .env_remove("ROUNDHOUSE_AUDIT")
        .output()
        .expect("run roundhouse");
    let _ = std::fs::remove_dir_all(&dir);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(!stderr.contains("Coercion#downcase"), "{stderr}");
}

/// The same module and caller, run: trimmed, blank and nil inputs.
#[test]
fn a_module_s_presence_runs_through_its_caller() {
    emit_and_run::real_blog()
        .write("app/models/coercion.rb", "module Coercion\n  module_function\n\n  def presence(str)\n    s = str.to_s.strip\n    s.empty? ? nil : s\n  end\nend\n")
        .write("app/models/origin.rb", "class Origin\n  def run(payload) = origin(payload)&.downcase\n\n  def origin(payload) = Coercion.presence(payload[\"origin\"])\nend\n")
        .run_ruby("got = [\" WEB \", \"  \", nil].map { |v| Origin.new.run({ \"origin\" => v }) }\nraise got.inspect unless got == [\"web\", nil, nil]\nputs \"module presence passed\"\n")
        .assert_passes();
}
