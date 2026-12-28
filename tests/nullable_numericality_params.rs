//! Nullable integer/float columns with `numericality:` validations must keep
//! the raw request string through `assign_from_*_params` / `update_from_*_params`
//! / `from_*_params` so `@<col>_before_type_cast` receives invalid inputs like
//! `"2,5"` instead of a prematurely coerced `2`, while blank strings still
//! assign `nil` for `allow_nil: true`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r##"
ActiveRecord::Schema.define do
  create_table "workers", force: :cascade do |t|
    t.string "name", null: false
    t.integer "max_jobs"
    t.float "weight"
  end
end
"##;

const MODEL: &str = r##"
class Worker < ApplicationRecord
  validates :name, presence: true
  validates :max_jobs, numericality: { only_integer: true, greater_than: 0 }, allow_nil: true
  validates :weight, numericality: { greater_than: 0 }, allow_nil: true
end
"##;

const CONTROLLER: &str = r##"
class WorkersController < ApplicationController
  def update
    @worker = Worker.find(params[:id])
    @worker.assign_attributes(worker_params)
    if @worker.save
      render plain: "ok:#{@worker.max_jobs.inspect}:#{@worker.weight.inspect}"
    else
      render plain: "invalid:#{@worker.errors.attribute_names.join(',')}", status: :unprocessable_entity
    end
  end

  private

  def worker_params
    params.require(:worker).permit(:name, :max_jobs, :weight)
  end
end
"##;

const ROUTES: &str = r##"
Rails.application.routes.draw do
  resources :workers, only: [:update]
end
"##;

const TEST_FILE: &str = r##"
class WorkersControllerTest < ActionDispatch::IntegrationTest
  test "rejects malformed decimal integer and float strings while allowing blank and valid values" do
    worker = Worker.create!(name: "alpha", max_jobs: 3, weight: 1.5)

    patch "/workers/#{worker.id}", params: { worker: { name: "alpha", max_jobs: "2,5", weight: "1.5" } }
    assert_response :unprocessable_entity
    assert_equal 3, worker.reload.max_jobs

    patch "/workers/#{worker.id}", params: { worker: { name: "alpha", max_jobs: "2.5", weight: "1.5" } }
    assert_response :unprocessable_entity
    assert_equal 3, worker.reload.max_jobs

    patch "/workers/#{worker.id}", params: { worker: { name: "alpha", max_jobs: "4", weight: "2,5" } }
    assert_response :unprocessable_entity
    assert_equal 3, worker.reload.max_jobs

    patch "/workers/#{worker.id}", params: { worker: { name: "alpha", max_jobs: "5", weight: "2.5" } }
    assert_response :success
    assert_equal 5, worker.reload.max_jobs
    assert_equal 2.5, worker.weight

    patch "/workers/#{worker.id}", params: { worker: { name: "alpha", max_jobs: "  ", weight: "" } }
    assert_response :success
    assert_nil worker.reload.max_jobs
    assert_nil worker.weight
  end
end
"##;

#[test]
fn nullable_numericality_params_preserve_raw_strings_for_validation() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/worker.rb"), MODEL.as_bytes().to_vec()),
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/workers_controller.rb"), CONTROLLER.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/integration/workers_controller_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let model_rb = files
        .get("app/models/worker.rb")
        .expect("emitted worker.rb");
    assert!(
        !model_rb.contains("p.max_jobs.to_i"),
        "nullable numericality param should not coerce via .to_i before setter:\n{model_rb}"
    );
    assert!(
        !model_rb.contains("p.weight.to_f"),
        "nullable numericality param should not coerce via .to_f before setter:\n{model_rb}"
    );

    let dir = std::env::temp_dir().join(format!("rh-nullable-num-{}", std::process::id()));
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
        .find(|k| k.ends_with("workers_controller_test.rb"))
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
