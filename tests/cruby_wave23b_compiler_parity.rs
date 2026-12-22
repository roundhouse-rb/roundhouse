//! End-to-end tests for Wave 23b compiler parity fixes:
//! 1. Minitest `def run` concern hook on CRuby (`TestBase#run` / `__rh_run_with`
//!    invoked by `render_autorun_shim` around `setup`, test body, and `teardown`).
//! 2. `_adapter_reload` raising `ActiveRecord::RecordNotFound` after finalizing
//!    the statement when the backing row has been deleted (`reload`/`lock!`/`with_lock`),
//!    while `lock!` on an unpersisted record returns `self` without reloading.
//! 3. Preserving keyword and kwrest parameters (`from_keyword` / `from_kwrest`)
//!    on `TestModule::inner_classes` for Ruby-family targets.
//! 4. Guarding `assoc_create_rewrite` when `declared` is `None` so plain model
//!    methods returning helper objects (e.g. `entry.memory.create!(...)`) are
//!    not rewritten into nonexistent `<Singular>.create!(parent_id: ...)`.
//! 5. Preventing `lower::blank` from constant-folding `CurrentAttributes`
//!    attribute reads typed `Ty::Nil` to `AlwaysNil`.
//! 6. Applying `normalizes` callbacks in `synth_index_write` (`record[:col] =` /
//!    `write_attribute`).
//! 7. Separating constant rebinding taint (`rebinding_tainted`) from mutable-value
//!    escape taint (`foreign_taint`) for immutable `Regexp` constants so an
//!    unrelated class escaping a same-named constant does not suppress
//!    `validates ..., format: { with: Other::KEY }`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r#"
ActiveRecord::Schema.define do
  create_table "entries", force: :cascade do |t|
    t.string "code", null: false
    t.string "note"
  end
end
"#;

const CURRENT_MODEL: &str = r#"
class Current < ActiveSupport::CurrentAttributes
  attribute :operation_id

  def self.operation_missing?
    operation_id.blank?
  end

  def self.operation_present?
    operation_id.present?
  end
end
"#;

const KEY_FORMAT: &str = r#"
module KeyFormat
  KEY = /\A[a-z0-9_]+\z/
end
"#;

const UNRELATED_KEY_ESCAPER: &str = r#"
class OtherPayload
  KEY = "payload"

  def self.extract(hash)
    k = KEY
    hash[k]
  end
end
"#;

const REBOUND_FORMAT: &str = r#"
module ReboundFormat
  REBOUND_KEY = /\A[a-z]+\z/
  if ENV["OVERRIDE_REBOUND_KEY"]
    REBOUND_KEY = /\A[0-9]+\z/
  end
end
"#;

const HELPER_SERVICE: &str = r#"
class HelperService
  def self.flag
    :real
  end

  def self.current_op_blank?
    Current.operation_id.blank?
  end

  def self.current_op_present?
    Current.operation_id.present?
  end
end
"#;

const ENTRY_MEMORY: &str = r#"
class EntryMemory
  attr_reader :entry

  def initialize(entry)
    @entry = entry
  end

  def create!(note:)
    @entry.update!(note: "mem:#{note}")
    @entry
  end
end
"#;

const ENTRY_MODEL: &str = r#"
class Entry < ApplicationRecord
  normalizes :code, with: ->(v) { v.to_s.strip.downcase }
  validates :code, presence: true, format: { with: KeyFormat::KEY }

  def memory
    EntryMemory.new(self)
  end
end
"#;

const BOOT_MIDDLEWARE_INITIALIZER: &str = r#"
class CustomTimingMiddleware
  KEY = "app.request_arrived_ms".freeze

  def initialize(app)
    @app = app
  end
end
"#;

const TEST_HELPER: &str = r#"
module WithStubbedHelperService
  def run
    HelperService.stub(:flag, :stubbed) { super }
  end
end

module SilentRunHook
  def run
    nil
  end
end

module RaisingAfterSkipRunHook
  def run
    super
  ensure
    raise "wrapper cleanup failed"
  end
end
"#;

const HOOK_EDGE_TEST: &str = r#"
require "test_helper"

class SilentHookTest < ActiveSupport::TestCase
  include SilentRunHook

  test "never reaches body" do
    assert true
  end
end
"#;

const SKIP_THEN_RAISE_HOOK_TEST: &str = r#"
require "test_helper"

class SkipThenRaiseHookTest < ActiveSupport::TestCase
  include RaisingAfterSkipRunHook

  test "skips then wrapper raises" do
    skip "skipped intentionally"
  end
end
"#;

const PARITY_TEST: &str = r#"
require "test_helper"

class Wave23bParityTest < ActiveSupport::TestCase
  include WithStubbedHelperService

  class FakeClient
    attr_reader :items, :labels, :extra

    def initialize(items, labels: [], **extra)
      @items = items
      @labels = labels
      @extra = extra
    end
  end

  setup do
    @flag_in_setup = HelperService.flag
  end

  test "def run concern hook wraps setup and test body" do
    assert_equal :stubbed, @flag_in_setup
    assert_equal :stubbed, HelperService.flag
  end

  test "reload and with_lock raise RecordNotFound on deleted row while unsaved lock! returns self" do
    unsaved = Entry.new(code: "fresh")
    assert_equal unsaved, unsaved.lock!

    entry = Entry.create!(code: "keep_1")
    Db.exec("DELETE FROM entries WHERE id = #{entry.id}")
    err = assert_raises(ActiveRecord::RecordNotFound) { entry.reload }
    assert_equal "id", err.primary_key
    assert_equal entry.id, err.id
    assert_raises(ActiveRecord::RecordNotFound) { entry.with_lock { :never } }
  end

  test "inner class preserves keyword and kwrest parameters" do
    client = FakeClient.new([1, 2], labels: ["a"], page: 3)
    assert_equal [1, 2], client.items
    assert_equal ["a"], client.labels
    assert_equal({ page: 3 }, client.extra)
  end

  test "non-association model method returning create!-capable helper is not rewritten" do
    entry = Entry.create!(code: "mem_1")
    result = entry.memory.create!(note: "saved")
    assert_equal entry.id, result.id
    assert_equal "mem:saved", entry.reload.note
  end

  test "CurrentAttributes reads are not constant-folded to AlwaysNil by blank lowering" do
    assert_equal true, HelperService.current_op_blank?
    assert_equal false, HelperService.current_op_present?
    assert_equal true, Current.operation_missing?
    assert_equal false, Current.operation_present?

    Current.set(operation_id: "op-42") do
      assert_equal false, HelperService.current_op_blank?
      assert_equal true, HelperService.current_op_present?
      assert_equal false, Current.operation_missing?
      assert_equal true, Current.operation_present?
    end
  end

  test "normalizes runs on index write and write_attribute" do
    entry = Entry.new
    entry[:code] = "  HELLO_1  "
    assert_equal "hello_1", entry.code

    entry.write_attribute(:code, "  WORLD_2  ")
    assert_equal "world_2", entry.code
  end

  test "cross-class immutable Regexp constant is not tainted by unrelated value escape" do
    assert_equal "v", OtherPayload.extract({ "payload" => "v" })
    valid = Entry.new(code: "abc_123")
    assert valid.valid?

    invalid = Entry.new(code: "bad!key")
    assert_not invalid.valid?
  end
end
"#;

#[test]
fn wave23b_compiler_parity_runs_on_cruby() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/current.rb"), CURRENT_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/key_format.rb"), KEY_FORMAT.as_bytes().to_vec()),
        (PathBuf::from("app/models/other_payload.rb"), UNRELATED_KEY_ESCAPER.as_bytes().to_vec()),
        (PathBuf::from("app/models/rebound_format.rb"), REBOUND_FORMAT.as_bytes().to_vec()),
        (PathBuf::from("app/models/helper_service.rb"), HELPER_SERVICE.as_bytes().to_vec()),
        (PathBuf::from("app/models/entry_memory.rb"), ENTRY_MEMORY.as_bytes().to_vec()),
        (PathBuf::from("app/models/entry.rb"), ENTRY_MODEL.as_bytes().to_vec()),
        (
            PathBuf::from("config/initializers/custom_timing.rb"),
            BOOT_MIDDLEWARE_INITIALIZER.as_bytes().to_vec(),
        ),
        (PathBuf::from("test/test_helper.rb"), TEST_HELPER.as_bytes().to_vec()),
        (PathBuf::from("test/models/wave23b_parity_test.rb"), PARITY_TEST.as_bytes().to_vec()),
        (PathBuf::from("test/models/silent_hook_test.rb"), HOOK_EDGE_TEST.as_bytes().to_vec()),
        (
            PathBuf::from("test/models/skip_then_raise_hook_test.rb"),
            SKIP_THEN_RAISE_HOOK_TEST.as_bytes().to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let emitted = target_files(&app, Path::new("."), BuildTarget::Ruby).expect("emit");

    // Verify scripts/app-suite's exact 2-space indent expectation on __t.__txn_test_*.
    let parity_src = emitted
        .iter()
        .find(|(rel, _)| rel == "test/models/wave23b_parity_test.rb")
        .map(|(_, content)| content.as_str())
        .expect("emitted parity test");
    let txn_count = parity_src
        .lines()
        .filter(|line| line.starts_with("  __t.__txn_test_"))
        .count();
    assert_eq!(txn_count, 7, "expected 7 two-space-indented __t.__txn_test_ lines:\n{parity_src}");

    let tmp_dir = std::env::temp_dir().join(format!(
        "roundhouse-wave23b-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).expect("mkdir tmp");
    for (rel, content) in &emitted {
        let dst = tmp_dir.join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&dst, content).expect("write");
    }

    let output = Command::new("ruby")
        .arg("test/models/wave23b_parity_test.rb")
        .current_dir(&tmp_dir)
        .output()
        .expect("run ruby test");
    let silent_out = Command::new("ruby")
        .arg("test/models/silent_hook_test.rb")
        .current_dir(&tmp_dir)
        .output()
        .expect("run silent hook test");
    let skip_raise_out = Command::new("ruby")
        .arg("test/models/skip_then_raise_hook_test.rb")
        .current_dir(&tmp_dir)
        .output()
        .expect("run skip-then-raise hook test");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "emitted wave23b test failed (status {:?})\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
        output.status.code(),
    );
    assert!(
        stdout.contains("Wave23bParityTest: 7 tests passed"),
        "unexpected test output:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(
        !silent_out.status.success(),
        "silent hook test must fail when run never calls super:\n{}",
        String::from_utf8_lossy(&silent_out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&silent_out.stdout).contains("test body did not run"),
        "expected 'test body did not run' in:\n{}",
        String::from_utf8_lossy(&silent_out.stdout)
    );
    assert!(
        !skip_raise_out.status.success(),
        "skip-then-raise hook test must fail when wrapper raises after skip:\n{}",
        String::from_utf8_lossy(&skip_raise_out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&skip_raise_out.stdout).contains("wrapper cleanup failed"),
        "expected 'wrapper cleanup failed' in:\n{}",
        String::from_utf8_lossy(&skip_raise_out.stdout)
    );
}
