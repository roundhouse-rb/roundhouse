//! End-to-end CRuby parity tests for Wave 24:
//! 1. `ActionDispatch::Request#content_type`, `ActionController::Base#successful?`,
//!    and fallback `Bundler.unbundled_env` when running emitted CRuby apps directly.
//! 2. `Db.column_value` UTF-8 coercion for valid UTF-8 SQLite TEXT expressions
//!    containing NUL bytes while preserving real BLOB columns as BINARY.
//! 3. `has_many` root association `Relation` caching onto the persisted owner
//!    (`_preload_<assoc>`) without leaking derived `.where(...)` clones into the
//!    full cache, and invalidating on mutations (`unload_records`).
//! 4. `DirtyCreateDefaultsBaseline` (diffing `saved_changes` on create against
//!    schema defaults) and `RelationRecordHashConditions` (`where(assoc: record)`
//!    for polymorphic and standard associations).
//! 5. Dasherizing `tag.<name>` element names (`tag.turbo_stream` -> `<turbo-stream>`).
//! 6. Synthesizing turbo-rails' built-in `layouts/turbo_rails/frame.html.erb`
//!    when a controller declares `layout "turbo_rails/frame"`.
//! 7. Route `redirect` blocks with `_`-prefixed unused params and route-file
//!    local helper lambdas (`with_query = ->(path, request) { ... }`), including
//!    `POST` `status: 307` redirects.
//! 8. Lazy `render layout: "..." do ... end` evaluation on CRuby so the block
//!    only executes when the layout partial reaches `<%= yield %>`.
//! 9. Cross-thread `ActiveJob.performed` & `Broadcasts` log visibility in CRuby
//!    test mode.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r#"
ActiveRecord::Schema.define do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.boolean "archived", default: false, null: false
  end

  create_table "items", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "title", null: false
    t.integer "position", default: 0, null: false
  end

  create_table "events", force: :cascade do |t|
    t.string "subject_type"
    t.integer "subject_id"
    t.string "kind", null: false
  end
end
"#;

const ROUTES: &str = r##"
Rails.application.routes.draw do
  with_query = ->(path, request) { request.query_string.present? ? "#{path}?#{request.query_string}" : path }

  get "old/tags", to: redirect { |_params, request| with_query.("/tags", request) }
  post "old/tags/:tag/items", constraints: { tag: /[^\/]+/ },
       to: redirect(status: 307) { |params, request| with_query.("/tags/#{params[:tag]}/items", request) }

  get "boards/list", to: "boards#list"
  get "boards/stream", to: "boards#stream"
  post "boards/echo_ct", to: "boards#echo_ct"
  get "frames/panel", to: "frames#panel"
end
"##;

const BOARD_MODEL: &str = r#"
class Board < ApplicationRecord
  has_many :items, -> { order(:position) }, inverse_of: :board
end
"#;

const ITEM_MODEL: &str = r#"
class Item < ApplicationRecord
  belongs_to :board, inverse_of: :items
end
"#;

const EVENT_MODEL: &str = r#"
class Event < ApplicationRecord
  belongs_to :subject, polymorphic: true, optional: true
end
"#;

const BOARDS_CONTROLLER: &str = r##"
class BoardsController < ApplicationController
  def list
    @items = Item.all.to_a
    @empty_msg = @items.empty? ? "No items" : nil
  end

  def stream
    render :stream, layout: false
  end

  def echo_ct
    ct = request.content_type.to_s
    render plain: "#{ct}|#{response.successful?}"
  end
end
"##;

const FRAMES_CONTROLLER: &str = r#"
class FramesController < ApplicationController
  layout "turbo_rails/frame"

  def panel
    @label = "Frame Body"
  end
end
"#;

const WRAPPER_PARTIAL: &str = r#"<% if empty %><p class="empty"><%= empty %></p><% else %><div class="wrapped"><%= yield %></div><% end %>"#;

const LIST_VIEW: &str = r#"<%= render layout: "boards/wrapper", locals: { empty: @empty_msg } do %><span class="first"><%= @items.first.title %></span><% end %>"#;

const STREAM_VIEW: &str = r#"<%= tag.turbo_stream action: :refresh, data: { source: "wave24" } do %><template>ok</template><% end %>"#;

const FRAME_PANEL_VIEW: &str = r#"<%= turbo_frame_tag "panel_1" do %><p><%= @label %></p><% end %>"#;

const PARITY_TEST: &str = r##"
require "test_helper"

class Wave24ParityTest < ActionDispatch::IntegrationTest
  test "tag.turbo_stream dasherizes custom element names" do
    get "/boards/stream"
    assert_response :success
    assert_select "turbo-stream[action=refresh][data-source=wave24]", count: 1
  end

  test "layout turbo_rails/frame wraps view in minimal html/head/body" do
    get "/frames/panel"
    assert_response :success
    assert_select "body > turbo-frame#panel_1", count: 1
    assert_select "body > *", count: 1
  end

  test "redirect block supports _-prefixed unused params, route-file local lambda, and POST 307" do
    get "/old/tags?q=abc"
    assert_redirected_to "/tags?q=abc"
    assert_equal 301, response.status

    post "/old/tags/beta/items?x=1"
    assert_redirected_to "/tags/beta/items?x=1"
    assert_equal 307, response.status
  end

  test "render layout block evaluates lazily so skipped yield never runs crashing body" do
    get "/boards/list"
    assert_response :success
    assert_select "p.empty", text: "No items"

    board = Board.create!(name: "Main")
    board.items.create!(title: "Alpha", position: 1)
    get "/boards/list"
    assert_response :success
    assert_select "div.wrapped span.first", text: "Alpha"
  end

  test "request.content_type and response.successful? work" do
    post "/boards/echo_ct", headers: { "CONTENT_TYPE" => "application/x-git-upload-pack-request" }
    assert_response :success
    assert_equal "application/x-git-upload-pack-request|true", response.body
  end

  test "Db.column_value decodes valid UTF-8 SQLite text with NUL bytes as UTF-8" do
    board = Board.create!(name: "UTF")
    Item.create!(board: board, title: "T\u00edtulo\x00fim", position: 1)
    stmt = Db.prepare("SELECT SUBSTR(title, 1, 50) FROM items LIMIT 1")
    val = nil
    begin
      val = Db.column_value(stmt, 0) if Db.step?(stmt)
    ensure
      Db.finalize(stmt)
    end
    assert_equal Encoding::UTF_8, val.encoding
    assert_equal "T\u00edtulo\x00fim · ok", "#{val} · ok"
  end

  test "has_many root proxy caches loaded records on persisted owner without leaking filtered clones" do
    board = Board.create!(name: "Cached")
    board.items.create!(title: "One", position: 1)
    board.items.create!(title: "Two", position: 2)
    fresh = Board.find(board.id)

    all_first = fresh.items.to_a
    assert fresh.items_loaded?
    assert_equal 2, all_first.length
    assert_same all_first.first, fresh.items.first
    assert_equal [ "One" ], fresh.items.first(1).map(&:title)

    filtered = fresh.items.where(position: 1).to_a
    assert_equal 1, filtered.length
    assert fresh.items_loaded?
    assert_equal 2, fresh.items.to_a.length

    fresh.items.create!(title: "Three", position: 3)
    assert_equal 3, fresh.items.to_a.length
    assert_equal [ "One", "Two" ], fresh.items.first(2).map(&:title)
    fresh.reload
    assert_not fresh.items_loaded?
    assert_equal 3, fresh.items.to_a.length
    assert_equal [ "One", "Two" ], fresh.items.first(2).map(&:title)
  end

  test "DirtyCreateDefaultsBaseline and polymorphic where(assoc: record)" do
    b1 = Board.create!(name: "DefaultFalse")
    assert_not b1.saved_change_to_archived?

    b2 = Board.create!(name: "ExplicitTrue", archived: true)
    assert b2.saved_change_to_archived?
    assert_equal [false, true], b2.saved_changes["archived"]

    ev = Event.create!(subject: b2, kind: "opened")
    assert_equal [ev.id], Event.where(subject: b2).pluck(:id)
    assert_equal [], Event.where(subject: b1).pluck(:id)
  end

  test "cross-thread ActiveJob.performed and Broadcasts log visibility in test mode" do
    Broadcasts.reset_log!
    before_jobs = ActiveJob.performed.length
    t = Thread.new do
      ActiveJob.record_performed("CrossThreadJob")
      Broadcasts.reset_log!
      Broadcasts.record(action: :refresh, stream: "board:1", target: "", html: "")
    end
    t.join
    assert_includes ActiveJob.performed[before_jobs..], "CrossThreadJob"
    assert_equal 1, Broadcasts.log.length
    assert_equal "board:1", Broadcasts.log.first[:stream]
  end
end
"##;

#[test]
fn wave24_parity_runs_on_cruby() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/board.rb"), BOARD_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/item.rb"), ITEM_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/event.rb"), EVENT_MODEL.as_bytes().to_vec()),
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/boards_controller.rb"), BOARDS_CONTROLLER.as_bytes().to_vec()),
        (PathBuf::from("app/controllers/frames_controller.rb"), FRAMES_CONTROLLER.as_bytes().to_vec()),
        (
            PathBuf::from("app/views/layouts/application.html.erb"),
            b"<!DOCTYPE html><html><body><%= yield %></body></html>\n".to_vec(),
        ),
        (PathBuf::from("app/views/boards/_wrapper.html.erb"), WRAPPER_PARTIAL.as_bytes().to_vec()),
        (PathBuf::from("app/views/boards/list.html.erb"), LIST_VIEW.as_bytes().to_vec()),
        (PathBuf::from("app/views/boards/stream.html.erb"), STREAM_VIEW.as_bytes().to_vec()),
        (PathBuf::from("app/views/frames/panel.html.erb"), FRAME_PANEL_VIEW.as_bytes().to_vec()),
        (PathBuf::from("test/test_helper.rb"), b"".to_vec()),
        (PathBuf::from("test/integration/wave24_parity_test.rb"), PARITY_TEST.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let emitted = target_files(&app, Path::new("."), BuildTarget::Ruby).expect("emit");

    let tmp_dir = std::env::temp_dir().join(format!(
        "roundhouse-wave24-{}-{}",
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
        .arg("test/models/wave24_parity_test.rb")
        .current_dir(&tmp_dir)
        .output()
        .expect("run ruby test");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "emitted wave24 test failed (status {:?})\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
        output.status.code(),
    );
    assert!(
        stdout.contains("Wave24ParityTest: 9 tests passed"),
        "unexpected test output:\n{stdout}\nSTDERR:\n{stderr}"
    );
}
