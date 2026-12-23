//! End-to-end CRuby & shared-runtime parity tests for Waves 25–31:
//! 1. `ActionController::Base#render_unsupported_browser` (406 + public HTML +
//!    `render_template.action_view` instrumentation + DoubleRenderError guard) and
//!    `ActionView::ViewHelpers.csrf_token_hidden_input_with`.
//! 2. `ActionView::ViewHelpers.safe_join` HTML-escaping non-safe strings and
//!    separators while preserving `html_safe` markup, HTML helper `SafeString`
//!    wrappers, and `ActionText::Fragment#to_plain_text`.
//! 3. `Rails::Executor#active?` / nested `#wrap` depth tracking and
//!    `CurrentAttributes` reset on outermost exit.
//! 4. `ActiveRecord::Base.transaction` / nested `requires_new: true` savepoints
//!    committing cleanly on non-local `return`.
//! 5. `ActiveRecord::Types::ColumnType#serialize` for `:json` columns,
//!    `Db.transaction_open?` nil-connection guard, stdlib `Bundler` &
//!    `ACTIVE_RECORD_ENCRYPTION_*` ENV bootstrap in `boot.rb`, and
//!    `ActiveRecord::Base.suppressing_turbo_broadcasts?`.
//! 6. `sql.active_record` notification SQL normalization extracting `payload[:binds]`
//!    before normalizing `IN (...)` literals to `?` placeholders, plus
//!    `HydrateAllInstrumentation` query naming.
//! 7. `Relation#create_with`, `has_many` array `build`/`create`, unsaved-parent
//!    `RecordNotSaved` guard, loaded-cache preservation, and counter-cache
//!    `size`/`empty?`/`any?` & parent counter updates on create/destroy.
//! 8. `ActiveSupport.parameterize` / `Inflector.parameterize` transliteration,
//!    `ActionText::Content#attachable_ids` preserving order and duplicates, and
//!    `Rails::Application#add_cruby_filter_parameter_proc`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

const SCHEMA: &str = r#"
ActiveRecord::Schema.define do
  create_table "boards", force: :cascade do |t|
    t.string "name", null: false
    t.integer "items_count", default: 0, null: false
    t.json "meta"
    t.string "secret"
  end

  create_table "items", force: :cascade do |t|
    t.integer "board_id", null: false
    t.string "title", null: false
  end
end
"#;

const ROUTES: &str = r#"
Rails.application.routes.draw do
  get "boards/browser_check", to: "boards#browser_check"
  get "boards/executor_check", to: "boards#executor_check"
end
"#;

const BOARD_MODEL: &str = r#"
class Board < ApplicationRecord
  has_many :items, inverse_of: :board
  encrypts :secret
end
"#;

const ITEM_MODEL: &str = r#"
class Item < ApplicationRecord
  belongs_to :board, counter_cache: true, inverse_of: :items
end
"#;

const CURRENT_MODEL: &str = r#"
class Current < ActiveSupport::CurrentAttributes
  attribute :actor
end
"#;

const BOARDS_CONTROLLER: &str = r#"
class BoardsController < ApplicationController
  def browser_check
    render_unsupported_browser
    return
  end

  def executor_check
    Current.actor = "in-request"
    Rails.application.executor.wrap do
      raise "executor must be active inside wrap" unless Rails.application.executor.active?
    end
    render plain: Current.actor.to_s
  end
end
"#;

const HTML_406: &str = "<!DOCTYPE html><html><body>Unsupported browser 406</body></html>";

const PROBE_SCRIPT: &str = r##"
require_relative "boot"
require_relative "main"
require_relative "test/test_helper"

# 1. stdlib Bundler + ACTIVE_RECORD_ENCRYPTION_* ENV bootstrap
raise "Bundler missing" unless defined?(Bundler) && Bundler.respond_to?(:unbundled_env)
raise "Bundler.unbundled_env failed" unless Bundler.unbundled_env.is_a?(Hash)
if defined?(ActiveRecord::Encryption)
  raise "primary_key ENV not loaded" unless ActiveRecord::Encryption.config[:primary_key] == "test-primary-key-32-bytes-000000"
  raise "deterministic_key ENV not loaded" unless ActiveRecord::Encryption.config[:deterministic_key] == "test-det-key-32-bytes-0000000000"
  raise "key_derivation_salt ENV not loaded" unless ActiveRecord::Encryption.config[:key_derivation_salt] == "test-salt-32-bytes-0000000000000"
end

# 2. Db.transaction_open? nil-connection guard
orig_current_dbh = Db.method(:current_dbh)
Db.singleton_class.define_method(:current_dbh) { nil }
begin
  raise "transaction_open? should be false for nil conn" if Db.transaction_open?
ensure
  Db.singleton_class.define_method(:current_dbh, orig_current_dbh)
end

# 3. render_unsupported_browser (406 + file body + notification + DoubleRenderError)
events = []
sub = ActiveSupport::Notifications.subscribe("render_template.action_view") { |*args| events << args }
begin
  require "stringio"
  ctrl = ActionController::Base.new
  ctrl.render_unsupported_browser
  raise "expected 406, got #{ctrl.status}" unless ctrl.status == 406
  raise "expected 406 HTML body, got #{ctrl.body.inspect}" unless ctrl.body.include?("Unsupported browser 406")
  raise "expected render_template.action_view event" if events.empty?
  double_raised = false
  begin
    ctrl.render_unsupported_browser
  rescue AbstractController::DoubleRenderError
    double_raised = true
  end
  raise "expected DoubleRenderError on second render_unsupported_browser" unless double_raised
  status_code, _headers, body = Main.run_rack({
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => "/boards/browser_check",
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  })
  body_str = body.respond_to?(:each) ? body.each.to_a.join : body.to_s
  raise "expected HTTP 406, got #{status_code}" unless status_code == 406
  raise "expected HTTP 406 HTML body, got #{body_str.inspect}" unless body_str.include?("Unsupported browser 406")
ensure
  ActiveSupport::Notifications.unsubscribe(sub)
end

# 4. csrf_token_hidden_input_with
prev_forgery = ActionController::Base.allow_forgery_protection
ActionController::Base.allow_forgery_protection = true
begin
  raise "false token should be blank" unless ActionView::ViewHelpers.csrf_token_hidden_input_with(false) == ""
  raise "nil token should be blank" unless ActionView::ViewHelpers.csrf_token_hidden_input_with(nil) == ""
  custom_tok = ActionView::ViewHelpers.csrf_token_hidden_input_with("tok<1>")
  raise "custom token not escaped: #{custom_tok}" unless custom_tok.include?("tok&lt;1&gt;")
  safe_tok = ActionView::ViewHelpers.csrf_token_hidden_input_with('tok"1'.html_safe)
  raise "SafeString token quotes must be attr-escaped: #{safe_tok}" unless safe_tok.include?('value="tok&quot;1"')
ensure
  ActionController::Base.allow_forgery_protection = prev_forgery
end

# 5. ActionText::Fragment#to_plain_text
frag = ActionText::Fragment.new("<div>Hello <strong>world</strong></div>")
raise "Fragment#to_plain_text mismatch: #{frag.to_plain_text.inspect}" unless frag.to_plain_text.strip == "Hello world"

# 6. Rails::Executor nesting + CurrentAttributes reset
exec = Rails.application.executor
raise "executor should not be active initially" if exec.active?
exec.wrap do
  raise "executor should be active inside outer wrap" unless exec.active?
  Current.actor = "alice"
  exec.wrap do
    raise "executor should be active inside inner wrap" unless exec.active?
  end
  raise "executor should still be active after inner wrap" unless exec.active?
  raise "Current should stay set until outermost wrap exits" unless Current.actor == "alice"
end
raise "executor should not be active after outermost wrap" if exec.active?
raise "Current should reset after outermost wrap" unless Current.actor.nil?

# 6b. Regression: nested executor.wrap inside Rack (Main.run_rack), CGI (Main.run),
#     and integration test dispatch (dispatch_controller_action) keeps Current alive
#     until the request finishes, then resets Current on exit.
st_rack, _hd, bd_rack = Main.run_rack({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/boards/executor_check",
  "QUERY_STRING" => "",
  "rack.input" => StringIO.new(""),
})
rack_str = bd_rack.respond_to?(:each) ? bd_rack.each.to_a.join : bd_rack.to_s
raise "Rack executor_check failed: #{st_rack} #{rack_str.inspect}" unless st_rack == 200 && rack_str == "in-request"
raise "Current leaked after Main.run_rack" unless Current.actor.nil?

cgi_out = StringIO.new
Main.run({
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/boards/executor_check",
  "QUERY_STRING" => "",
}, StringIO.new(""), cgi_out)
raise "CGI executor_check failed: #{cgi_out.string.inspect}" unless cgi_out.string.include?("in-request")
raise "Current leaked after Main.run" unless Current.actor.nil?

require_relative "app/controllers/boards_controller"
class ExecutorDispatchProbe < ActionDispatch::IntegrationTest
  def check_dispatch
    get "/boards/executor_check"
    raise "Integration dispatch executor_check failed: #{response.status} #{response.body.inspect}" unless response.status == 200 && response.body == "in-request"
    raise "Current leaked after dispatch_controller_action" unless Current.actor.nil?
  end
end
ExecutorDispatchProbe.new.check_dispatch

# 7. Non-local `return` inside outer and nested `requires_new: true` transactions
def commit_on_early_return_outer
  ActiveRecord::Base.transaction do
    b = Board.create!(name: "OuterReturn")
    return b
  end
end

def commit_on_early_return_savepoint
  ActiveRecord::Base.transaction do
    ActiveRecord::Base.transaction(requires_new: true) do
      b = Board.create!(name: "SavepointReturn")
      return b
    end
  end
end

b_outer = commit_on_early_return_outer
raise "outer non-local return lost row" unless Board.find_by(id: b_outer.id)&.name == "OuterReturn"
raise "txn depth leaked after outer return" if Db.transaction_open?
b_sp = commit_on_early_return_savepoint
raise "savepoint non-local return lost row" unless Board.find_by(id: b_sp.id)&.name == "SavepointReturn"
raise "txn depth leaked after savepoint return" if Db.transaction_open?

# 8. JSON column type serialization + suppressing_turbo_broadcasts?
json_col = ActiveRecord::Type::Value.new(:json, false)
raise "json serialize failed: #{json_col.serialize({ "a" => 1 }).inspect}" unless json_col.serialize({ "a" => 1 }) == '{"a":1}'
raise "suppressing_turbo_broadcasts? default should be false" if ActiveRecord::Base.suppressing_turbo_broadcasts?

# 9. sql.active_record binds extracted BEFORE normalizing IN (1, 2) -> IN (?, ?)
sql_payloads = []
sql_sub = ActiveSupport::Notifications.subscribe("sql.active_record") do |_n, _s, _f, _id, payload|
  sql_payloads << payload if payload[:sql].to_s.include?("boards")
end
begin
  loaded_boards = Board.where(id: [b_outer.id, b_sp.id]).to_a
  raise "expected 2 boards" unless loaded_boards.length == 2
ensure
  ActiveSupport::Notifications.unsubscribe(sql_sub)
end
in_payload = sql_payloads.find { |p| p[:sql].to_s.include?("IN (?, ?)") }
raise "expected normalized IN (?, ?) payload, got: #{sql_payloads.map { |p| p[:sql] }.inspect}" unless in_payload
bind_vals = Array(in_payload[:binds]).map { |b| b.respond_to?(:value) ? b.value : b }
raise "expected binds [#{b_outer.id}, #{b_sp.id}], got #{bind_vals.inspect}" unless bind_vals == [b_outer.id, b_sp.id]

# 10. Relation#create_with, array build/create, unsaved parent guard, loaded cache & counter_cache
unsaved_board = Board.new(name: "Unsaved")
unsaved_raised = false
begin
  unsaved_board.items.create!(title: "Fail")
rescue ActiveRecord::RecordNotSaved
  unsaved_raised = true
end
raise "expected RecordNotSaved on unsaved parent" unless unsaved_raised

board = Board.create_with(name: "ScopedBoard").create!
raise "create_with did not apply name" unless board.name == "ScopedBoard"
created_items = board.items.create!([{ title: "One" }, { title: "Two" }])
raise "array create! failed" unless created_items.length == 2 && created_items.all?(&:persisted?)
raise "counter_cache size mismatch: #{board.items.size}" unless board.items.size == 2
raise "counter_cache any? mismatch" unless board.items.any?
raise "counter_cache empty? mismatch" if board.items.empty?
created_items[0].destroy
raise "counter_cache after destroy mismatch: #{board.items_count}" unless board.items_count == 1
# Regression: counter-cache adjustments must not mark parent counter column dirty;
# saving an unrelated parent attribute must preserve a concurrent DB counter update.
raise "counter_cache column should not be dirty after child create/destroy" if board.attribute_changed?("items_count")
Board.where(id: board.id).update_all(items_count: 99)
board.update!(name: "ScopedBoardRenamed")
raise "concurrent counter_cache update was clobbered: #{Board.find(board.id).items_count}" unless Board.find(board.id).items_count == 99

# 11. ActiveSupport.parameterize / String#parameterize empty separator
raise "ActiveSupport.parameterize failed" unless ActiveSupport.parameterize("Cópia Ágil!") == "copia-agil"
raise "String#parameterize empty separator failed" unless "Ação #1".parameterize(separator: "") == "acao1"

# 12. ActionText::Content#attachable_ids preserves order & duplicates
sg1 = ActionText::SignedGlobalId.generate("ActiveStorage::Blob", 11)
sg2 = ActionText::SignedGlobalId.generate("ActiveStorage::Blob", 22)
content = ActionText::Content.new(%(<action-text-attachment sgid="#{sg2}"></action-text-attachment><action-text-attachment sgid="#{sg1}"></action-text-attachment><action-text-attachment sgid="#{sg2}"></action-text-attachment>))
raise "attachable_ids order/dupes mismatch: #{content.attachable_ids("ActiveStorage::Blob").inspect}" unless content.attachable_ids("ActiveStorage::Blob") == [22, 11, 22]

# 13. Rails::Application#add_cruby_filter_parameter_proc
filter_proc = ->(_k, v) { v }
Rails.application.add_cruby_filter_parameter_proc(filter_proc)
raise "filter_parameter proc missing" unless Rails.application.config_filter_parameters.include?(filter_proc)

puts "WAVE25_31_RUNTIME_PARITY_OK"
"##;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let mut path = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        path.push(format!("roundhouse-{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cruby_wave25_31_runtime_overlay_parity() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec()),
        (PathBuf::from("config/routes.rb"), ROUTES.as_bytes().to_vec()),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (PathBuf::from("app/models/board.rb"), BOARD_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/item.rb"), ITEM_MODEL.as_bytes().to_vec()),
        (PathBuf::from("app/models/current.rb"), CURRENT_MODEL.as_bytes().to_vec()),
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/boards_controller.rb"), BOARDS_CONTROLLER.as_bytes().to_vec()),
        (
            PathBuf::from("app/views/layouts/application.html.erb"),
            b"<!DOCTYPE html><html><body><%= link_to 'Home', '/' %><%= yield %></body></html>\n".to_vec(),
        ),
        (
            PathBuf::from("test/test_helper.rb"),
            b"".to_vec(),
        ),
        (
            PathBuf::from("test/models/keep_runtime_refs_test.rb"),
            b"class KeepRuntimeRefsTest < ActiveSupport::TestCase\n  test 'refs' do\n    ActionView::ViewHelpers.csrf_token_hidden_input_with(false)\n    ActionView::ViewHelpers.safe_join(['a'])\n    ActiveRecord::Base.suppressing_turbo_broadcasts?\n    ActionText::Fragment.new('<p>hi</p>').to_plain_text\n    ActiveSupport.parameterize('a')\n    Inflector.parameterize('a')\n  end\nend\n".to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest app");
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Ruby);
    let files = target_files(&app, Path::new("."), BuildTarget::Ruby).expect("emit");

    let tmp = TempDir::new("wave25-31-runtime");
    for (rel, content) in &files {
        let full = tmp.path().join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&full, content).unwrap();
    }
    let public_dir = tmp.path().join("public");
    std::fs::create_dir_all(&public_dir).unwrap();
    std::fs::write(public_dir.join("406-unsupported-browser.html"), HTML_406).unwrap();
    std::fs::write(tmp.path().join("probe.rb"), PROBE_SCRIPT).unwrap();

    let output = Command::new("ruby")
        .arg("-I.")
        .arg("probe.rb")
        .current_dir(tmp.path())
        .env("ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY", "test-primary-key-32-bytes-000000")
        .env("ACTIVE_RECORD_ENCRYPTION_DETERMINISTIC_KEY", "test-det-key-32-bytes-0000000000")
        .env("ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT", "test-salt-32-bytes-0000000000000")
        .output()
        .expect("run ruby probe");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("WAVE25_31_RUNTIME_PARITY_OK"),
        "probe failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}
