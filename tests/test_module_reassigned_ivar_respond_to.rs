//! A test module ivar initialized to `nil` (or a value) in `setup` and
//! reassigned to a callable or different value in a test must not keep its
//! narrow `setup` type when analyzing helpers or test bodies — otherwise
//! `@reply.respond_to?(:call) ? @reply.call(x) : @reply` folds to `@reply`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const TEST_FILE: &str = r##"
class DynamicReplyTest < ActiveSupport::TestCase
  setup do
    @reply = nil
  end

  test "uses callable assigned in test inside helper" do
    @reply = ->(arg) { "called:#{arg}" }
    assert_equal "called:ok", invoke_reply("ok")
  end

  test "uses static value assigned in test inside helper" do
    @reply = "static"
    assert_equal "static", invoke_reply("ignored")
  end

  test "keeps inline respond_to? guard inside test body" do
    @reply = ->(arg) { "inline:#{arg}" }
    result = @reply.respond_to?(:call) ? @reply.call("yes") : @reply
    assert_equal "inline:yes", result
  end

  test "keeps inline respond_to? guard after helper reassigns ivar" do
    assign_callable_reply
    result = @reply.respond_to?(:call) ? @reply.call("helper") : @reply
    assert_equal "helper:helper", result
  end

  test "preserves retained nil across short-circuit &&= assignment" do
    @reply &&= "text"
    result = @reply.respond_to?(:to_str) ? "string" : "not-string"
    assert_equal "not-string", result
  end

  private

  def assign_callable_reply
    @reply = ->(arg) { "helper:#{arg}" }
  end

  def invoke_reply(arg)
    @reply.respond_to?(:call) ? @reply.call(arg) : @reply
  end
end
"##;

#[test]
fn reassigned_setup_ivar_keeps_respond_to_call_in_test_helpers_and_tests() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/dynamic_reply_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let test_path = files
        .keys()
        .find(|k| k.ends_with("dynamic_reply_test.rb"))
        .expect("emitted test file")
        .clone();
    let emitted = &files[&test_path];
    assert!(
        emitted.contains("@reply.respond_to?(:call)"),
        "helper/test respond_to?(:call) should not be folded away:\n{emitted}"
    );

    let dir = std::env::temp_dir().join(format!("rh-reassigned-ivar-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, content) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }

    let output = Command::new("ruby")
        .arg("-Ilib:test")
        .arg(&test_path)
        .current_dir(&dir)
        .output()
        .expect("run emitted test");
    let _ = std::fs::remove_dir_all(&dir);

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "emitted test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
