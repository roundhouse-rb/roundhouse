//! On CRuby, if a test stubs or singleton-overrides a model class method such
//! as `Setting.stub(:pluck, ...)`, Arel lowering must not inline
//! `Setting.pluck(:value)` directly to raw `Db.prepare` SQL and bypass the stub.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r##"
ActiveRecord::Schema.define do
  create_table "settings", force: :cascade do |t|
    t.integer "code", null: false
  end
  create_table "policies", force: :cascade do |t|
    t.integer "selected_code"
  end
end
"##;

const SETTING_MODEL: &str = r##"
class Setting < ApplicationRecord
end
"##;

const POLICY_MODEL: &str = r##"
class Policy < ApplicationRecord
  def sync_codes
    Setting.pluck(:code)
  end
end
"##;

const TEST_FILE: &str = r##"
class PolicyStubPluckTest < ActiveSupport::TestCase
  test "model class method stub is honored instead of bypassed by arel inlining" do
    Setting.create!(code: 10)
    policy = Policy.create!
    assert_equal [10], policy.sync_codes

    calls = 0
    fake_pluck = lambda do |*cols|
      calls += 1
      [99]
    end
    result = Setting.stub(:pluck, fake_pluck) { policy.sync_codes }
    assert_equal 1, calls
    assert_equal [99], result
  end
end
"##;

#[test]
fn cruby_stubbed_model_class_method_is_not_bypassed_by_arel_inlining() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/setting.rb"), SETTING_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/policy.rb"), POLICY_MODEL.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/policy_stub_pluck_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let policy_rb = files
        .get("app/models/policy.rb")
        .expect("emitted policy.rb");
    assert!(
        policy_rb.contains("Setting.pluck"),
        "stubbed Setting.pluck should stay on Ruby dispatch:\n{policy_rb}"
    );

    let dir = std::env::temp_dir().join(format!("rh-stubbed-arel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (rel, content) in &files {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }

    let test_path = files
        .keys()
        .find(|k| k.ends_with("policy_stub_pluck_test.rb"))
        .expect("emitted test file")
        .clone();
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
