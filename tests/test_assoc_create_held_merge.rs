//! A test calling `@parent.children.create!(...)` on a held `has_many`
//! association (including one with an ordering scope and explicit `inverse_of:`)
//! must register the created record via `__hold_<assoc>` and keep its inverse
//! owner, so loading `@parent.children` reuses the in-memory record and
//! `child.reload` is visible through `@parent.children` just like Rails.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r##"
ActiveRecord::Schema.define do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "stages", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "name", null: false
    t.integer "position", default: 0, null: false
    t.string "note"
  end
end
"##;

const BOARD_MODEL: &str = r##"
class Board < ApplicationRecord
  has_many :stages, -> { order(:position, :id) }, dependent: :destroy, inverse_of: :board

  def add_stage(name, position: 0)
    stages.create!(name: name, position: position)
  end

  def stage_named(name)
    stages.find { |s| s.name == name }
  end
end
"##;

const STAGE_MODEL: &str = r##"
class Stage < ApplicationRecord
  belongs_to :board, inverse_of: :stages
end
"##;

const TEST_FILE: &str = r##"
class HeldAssocCreateTest < ActiveSupport::TestCase
  setup do
    @board = Board.create!(name: "Main")
  end

  test "reloading a record created via held has_many updates the owner collection cache" do
    stage = @board.stages.create!(name: "CHECK", position: 1)
    assert_same @board, stage.board

    # Load @board.stages into memory (which merges the held `stage` instance).
    assert_nil @board.stage_named("CHECK").note

    # Update the row out-of-band (as a separate request would), then reload `stage`.
    Stage.where(id: stage.id).update_all(note: "updated")
    stage.reload

    assert_equal "updated", @board.stage_named("CHECK").note
  end
end
"##;

#[test]
fn test_held_has_many_create_registers_record_and_merges_on_load() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), b"Rails.application.routes.draw do\nend\n".to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/board.rb"), BOARD_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/stage.rb"), STAGE_MODEL.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/models/held_assoc_create_test.rb"), TEST_FILE.as_bytes().to_vec()),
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
        .find(|k| k.ends_with("held_assoc_create_test.rb"))
        .expect("emitted test file")
        .clone();
    let emitted = &files[&test_path];
    assert!(
        emitted.contains("__hold_stages"),
        "expected @board.stages.create! to hold the created record:\n{emitted}"
    );

    let dir = std::env::temp_dir().join(format!("rh-held-assoc-create-{}", std::process::id()));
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
