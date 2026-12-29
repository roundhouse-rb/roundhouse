//! Rails wraps every `ActiveSupport::TestCase` example in
//! `Rails.application.executor.wrap`, keeping the ActiveRecord query cache
//! active across multiple integration requests within the same test (invalidated
//! automatically on SQL writes and torn down at the end of each test).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r##"
ActiveRecord::Schema.define do
  create_table "items", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "visitors", force: :cascade do |t|
    t.string "last_view"
  end
end
"##;

const CONTROLLER: &str = r##"
class ItemsController < ApplicationController
  def index
    @items = Item.where(name: "alpha").to_a
    v = Visitor.first!
    v.update!(last_view: "index") if v.last_view != "index"
    @count = Item.count
    render plain: "#{@items.size}:#{@count}"
  end
end
"##;

const ROUTES: &str = r##"
Rails.application.routes.draw do
  resources :items, only: [:index]
end
"##;

const TEST_FILE: &str = r##"
class ItemsQueryCacheTest < ActionDispatch::IntegrationTest
  test "repeated integration request hits query cache for reads after the first request's write" do
    Item.create!(name: "alpha")
    Visitor.create!(last_view: nil)

    # First request: SELECT items -> UPDATE visitor (clears cache) -> SELECT COUNT(*) (uncached, then cached)
    first_queries = []
    first_counter = ->(*, payload) do
      next if payload[:cached]
      first_queries << payload[:sql] if payload[:sql] =~ /\bFROM\s+"?items"?\b/i
    end
    ActiveSupport::Notifications.subscribed(first_counter, "sql.active_record") { get "/items" }
    assert_response :success
    assert_equal 2, first_queries.size

    # Second request: SELECT items (uncached) -> no UPDATE -> SELECT COUNT(*) (replayed from query cache!)
    second_queries = []
    second_counter = ->(*, payload) do
      next if payload[:cached]
      second_queries << payload[:sql] if payload[:sql] =~ /\bFROM\s+"?items"?\b/i
    end
    ActiveSupport::Notifications.subscribed(second_counter, "sql.active_record") { get "/items" }
    assert_response :success

    assert_equal 1, second_queries.size
    assert second_queries.none? { |sql| sql.upcase.include?("COUNT") }
  end

    test "writes and release_connection invalidate the test query cache and cache resets between tests" do
    assert_equal 0, Item.count
    Item.create!(name: "beta")
    assert_equal 1, Item.count
    ActiveRecord::Base.connection_pool.release_connection
    queries = []
    counter = ->(*, payload) do
      next if payload[:cached]
      queries << payload[:sql] if payload[:sql] =~ /\bFROM\s+"?items"?\b/i
    end
    ActiveSupport::Notifications.subscribed(counter, "sql.active_record") { assert_equal 1, Item.count }
    assert_equal 1, queries.size
  end
end
"##;

const APP_RB_81: &str = r##"
module DemoApp
  class Application < Rails::Application
    config.load_defaults 8.1
  end
end
"##;

const APP_RB_DISABLED: &str = r##"
module DemoApp
  class Application < Rails::Application
    config.load_defaults 8.1
    config.active_support.executor_around_test_case = false
  end
end
"##;

const DISABLED_TEST_FILE: &str = r##"
class ItemsNoTestQueryCacheTest < ActionDispatch::IntegrationTest
  test "queries outside a request are not cached when executor_around_test_case is false" do
    Item.create!(name: "alpha")
    queries = []
    counter = ->(*, payload) do
      next if payload[:cached]
      queries << payload[:sql] if payload[:sql] =~ /\bFROM\s+"?items"?\b/i
    end
    ActiveSupport::Notifications.subscribed(counter, "sql.active_record") do
      assert_equal 1, Item.count
      assert_equal 1, Item.count
    end
    assert_equal 2, queries.size
  end
end
"##;

#[test]
fn cruby_test_runner_enables_query_cache_per_test_like_rails() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("config/application.rb"), APP_RB_81.as_bytes().to_vec()),
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/item.rb"), b"class Item < ApplicationRecord\nend\n".to_vec()),
        (PathBuf::from("app/models/visitor.rb"), b"class Visitor < ApplicationRecord\nend\n".to_vec()),
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/items_controller.rb"), CONTROLLER.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/integration/items_query_cache_test.rb"), TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let dir = std::env::temp_dir().join(format!("rh-test-qcache-{}", std::process::id()));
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
        .find(|k| k.ends_with("items_query_cache_test.rb"))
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

#[test]
fn cruby_test_runner_skips_test_query_cache_when_executor_disabled() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("config/application.rb"), APP_RB_DISABLED.as_bytes().to_vec()),
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/item.rb"), b"class Item < ApplicationRecord\nend\n".to_vec()),
        (PathBuf::from("app/models/visitor.rb"), b"class Visitor < ApplicationRecord\nend\n".to_vec()),
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/items_controller.rb"), CONTROLLER.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/integration/items_no_test_query_cache_test.rb"), DISABLED_TEST_FILE.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files: HashMap<String, String> = target_files(&app, Path::new("."), BuildTarget::Ruby)
        .expect("emit")
        .into_iter()
        .collect();

    let dir = std::env::temp_dir().join(format!("rh-test-no-qcache-{}", std::process::id()));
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
        .find(|k| k.ends_with("items_no_test_query_cache_test.rb"))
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
