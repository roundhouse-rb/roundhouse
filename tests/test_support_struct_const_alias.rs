//! A test class aliasing a `Struct.new(...)` or `Data.define(...)` constant
//! defined inside a required `test/support/` module (e.g.
//! `Reply = FakeApi::Reply`) must resolve that constant to the hoisted test
//! inner class instead of emitting `constant not supported (all targets)`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SUPPORT_FILE: &str = r##"
module FakeApi
  Reply = Struct.new(:status, :body)

  class Client
    def call(status, body)
      Reply.new(status, body)
    end
  end
end
"##;

const TEST_FILE: &str = r##"
require "test_helper"
require_relative "../support/fake_api"

class FakeApiAliasTest < ActiveSupport::TestCase
  Reply = FakeApi::Reply
  Client = FakeApi::Client

  test "aliases Struct.new constant from test support module" do
    direct = Reply.new(429, "slow down")
    assert_equal 429, direct.status
    assert_equal "slow down", direct.body

    via_client = Client.new.call(200, "ok")
    assert_kind_of Reply, via_client
    assert_equal 200, via_client.status
  end
end
"##;

#[test]
fn test_class_constant_alias_resolves_test_support_struct_class() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), b"ActiveRecord::Schema.define do\nend\n".to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/support/fake_api.rb"), SUPPORT_FILE.as_bytes().to_vec()),
        (PathBuf::from("test/models/fake_api_alias_test.rb"), TEST_FILE.as_bytes().to_vec()),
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
        .find(|k| k.ends_with("fake_api_alias_test.rb"))
        .expect("emitted test file")
        .clone();
    let emitted = &files[&test_path];
    assert!(
        !emitted.contains("constant not supported"),
        "FakeApi::Reply alias should resolve cleanly:\n{emitted}"
    );
    assert!(
        emitted.contains("Reply = FakeApi::Reply"),
        "expected constant alias in emitted test:\n{emitted}"
    );

    let dir = std::env::temp_dir().join(format!("rh-test-struct-alias-{}", std::process::id()));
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
