//! `owner.children.sole` on CRuby is lowered through `ActiveSupport.sole`
//! because a `has_many` reader types as `Array[Child]`, yet returns an
//! unloaded `ActiveRecord::Relation` / `UnloadedCollectionProxy` at runtime.
//! Delegating relation and collection-proxy receivers to `#sole` preserves
//! Rails' `LIMIT 2` probe without prematurely loading the association cache,
//! so a subsequent `owner.children.reorder(:id).last` sees newly created rows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r##"
ActiveRecord::Schema.define do
  create_table "observers", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "checks", force: :cascade do |t|
    t.integer "observer_id", null: false
    t.string "note", null: false
  end
end
"##;

const OBSERVER_MODEL: &str = r##"
class Observer < ApplicationRecord
  has_many :checks, -> { order(id: :desc) }, dependent: :delete_all, inverse_of: :observer
  has_many :plain_checks, class_name: "Check", foreign_key: :observer_id
end
"##;

const CHECK_MODEL: &str = r##"
class Check < ApplicationRecord
  belongs_to :observer, inverse_of: :checks
end
"##;

const TEST_FILE: &str = r##"
class SoleAssociationTest < ActiveSupport::TestCase
  test "has_many.sole does not load the association cache so later reorder.last sees new rows" do
    observer = Observer.create!(name: "Alpha")
    first = Check.create!(observer: observer, note: "first")

    assert_equal first.id, observer.checks.sole.id

    second = Check.create!(observer: observer, note: "second")
    assert_equal second.id, observer.checks.reorder(:id).last.id
    assert_equal "second", observer.checks.reorder(:id).last.note

    assert_raises(ActiveRecord::SoleRecordExceeded) { observer.checks.sole }
  end

  test "unscoped UnloadedCollectionProxy#sole raises ActiveRecord errors and stays unloaded" do
    empty_obs = Observer.create!(name: "Empty")
    assert_raises(ActiveRecord::RecordNotFound) { empty_obs.plain_checks.sole }
    refute empty_obs.association(:plain_checks).loaded?

    first = Check.create!(observer: empty_obs, note: "one")
    assert_equal first.id, empty_obs.plain_checks.sole.id
    refute empty_obs.association(:plain_checks).loaded?

    Check.create!(observer: empty_obs, note: "two")
    assert_raises(ActiveRecord::SoleRecordExceeded) { empty_obs.plain_checks.sole }
    refute empty_obs.association(:plain_checks).loaded?
  end

  test "ActiveSupport.sole still works on plain arrays" do
    assert_equal 42, [42].sole
  end
end
"##;

#[test]
fn cruby_active_support_sole_delegates_relations_without_loading_assoc_cache() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/observer.rb"), OBSERVER_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/check.rb"), CHECK_MODEL.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/sole_association_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let dir = std::env::temp_dir().join(format!("rh-sole-rel-{}", std::process::id()));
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
        .find(|k| k.ends_with("sole_association_test.rb"))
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
