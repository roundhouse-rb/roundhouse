//! Wave 12 CRuby runtime & compiler parity regressions:
//! - Constant and expression `attribute ..., default:` values
//! - Anonymous rest `|*|` on `lambda`, `define_method`, and `define_singleton_method`
//! - Nullable `belongs_to` `update!(assoc: nil_var)` nil guard
//! - Route `query_suffix` omitting top-level `nil` values (while `Hash#to_query` keeps Rails behavior)
//! - Bare-name heuristic route params using `ActiveSupport.to_param` for non-record String ivars
//! - Dynamic form-builder field names (`form.label "credentials_#{k}"`, `fields_for` dynamic inputs) without leaking Hash credentials
//! - Typed-field `Params` parity on CRuby (`[]` nil for absent, `to_h` omitting absent/excepted, `key?`/`has_key?`/`include?`, `empty?`)
//! - `ActiveJob` `discard_on` & `retry_on` with `&HANDLER` and enqueued record deserialization
//! - 404 response on unmatched route under `config.action_dispatch.show_exceptions = :rescuable`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave12_all_fixes_end_to_end() {
    let run = emit_and_run::empty_app()
        .write(
            "config/application.rb",
            "module Wave12App\n  class Application < Rails::Application\n  end\nend\n",
        )
        .write(
            "config/environments/test.rb",
            r#"Rails.application.configure do
  config.action_dispatch.show_exceptions = :rescuable
end
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :connectors do |t|
    t.string :name
    t.text :credentials
  end

  create_table :loops do |t|
    t.string :name
    t.integer :wip
    t.string :orchestration_mode
    t.integer :connector_id
  end

  create_table :tags do |t|
    t.string :name
  end

  create_table :boards do |t|
    t.string :name
    t.boolean :template, default: false
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/connector.rb",
            r#"class Connector < ApplicationRecord
  serialize :credentials, coder: JSON
end
"#,
        )
        .write(
            "app/models/loop.rb",
            r#"class Loop < ApplicationRecord
  DEFAULT_WIP = 2
  MODES = { "rounds" => "Rounds", "session" => "Session" }.freeze
  DEFAULT_MODE = MODES.keys.first

  belongs_to :connector, optional: true
  attribute :wip, :integer, default: DEFAULT_WIP
  attribute :orchestration_mode, :string, default: DEFAULT_MODE

  def set_network!(target)
    update!(connector: target)
  end
end
"#,
        )
        .write(
            "app/models/tag.rb",
            "class Tag < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  has_one_attached :background_image
end
"#,
        )
        .write(
            "app/models/token_helper.rb",
            r#"class TokenHelper
  define_singleton_method(:mark_busy) { |*| :busy_marked }

  def self.run_lambda
    fn = ->(*) { :lambda_ok }
    fn.call(1, 2, 3)
  end
end
"#,
        )
        .write(
            "app/models/sample_errors.rb",
            r#"module SampleErrors
  class BaseError < StandardError; end
  class TransientError < BaseError; end
end
"#,
        )
        .write(
            "app/jobs/application_job.rb",
            "class ApplicationJob < ActiveJob::Base\nend\n",
        )
        .write(
            "app/jobs/sample_job.rb",
            r##"class SampleJob < ApplicationJob
  LOGGED = []
  RUNS = []
  LOG_FAILURE = ->(job, error) { LOGGED << "[job] #{job.arguments.first}: #{error.message}" }

  discard_on ActiveJob::DeserializationError
  discard_on SampleErrors::BaseError, &LOG_FAILURE
  retry_on SampleErrors::TransientError, wait: :polynomially_longer, attempts: 4, &LOG_FAILURE

  def perform(action, record = nil)
    RUNS << [action, record&.id]
    case action
    when "fatal"
      raise SampleErrors::BaseError, "permanent failure"
    when "transient"
      raise SampleErrors::TransientError, "rate limited"
    end
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :boards, only: [:update]
  resources :connectors, only: [:edit]
  get "/workstreams/:id", to: "workstreams#show", as: :workstream
  get "/items", to: "items#index", as: :items
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  def update
    @board = Board.find(params[:id])
    summary = {
      "has_template" => board_params.key?(:template),
      "has_key_name" => board_params.has_key?("name"),
      "includes_usage" => board_params.include?(:usage_base),
      "usage_base" => board_params[:usage_base],
      "to_h" => board_params.except(:background_image, :usage_base).to_h,
      "except_all_empty" => board_params.except(:name, :template, :usage_base, :background_image).empty?,
      "except_all_present" => board_params.except(:name, :template, :usage_base, :background_image).present?
    }
    render json: summary
  end

  private

  def board_params
    params.require(:board).permit(:name, :template, :usage_base, :background_image)
  end
end
"#,
        )
        .write(
            "app/controllers/workstreams_controller.rb",
            r##"class WorkstreamsController < ApplicationController
  def show
    @tag = params[:id].to_s
    @path = workstream_path(@tag)
    @query_url = items_path(filter: nil, tag: @tag, empty: "")
    render plain: "#{@path}|#{@query_url}"
  end
end
"##,
        )
        .write(
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  def index\n    render plain: 'ok'\n  end\nend\n",
        )
        .write(
            "app/controllers/connectors_controller.rb",
            r#"class ConnectorsController < ApplicationController
  def edit
    @connector = Connector.find(params[:id])
    @fields = [
      { key: "api_key", label: "API Key", kind: "password" },
      { key: "endpoint", label: "Endpoint", kind: "text", typed: "https://example.test?a=1&b=<x>" },
      { key: "notes", label: "Notes", kind: "textarea", typed: "line1\n<tag>" },
      { key: "limit", label: "Limit", kind: "number", typed: 10 },
      { key: "mode", label: "Mode", kind: "select", options: [["Fast", "fast"], ["Safe", "safe"]], typed: "safe" }
    ]
  end
end
"#,
        )
        .write(
            "app/views/connectors/edit.html.erb",
            r#"<%= form_with model: @connector, url: "/connectors/#{@connector.id}" do |form| %>
  <% @fields.each do |field| %>
    <%= form.label "credentials_#{field[:key]}", field[:label] %>
    <%= form.fields_for :credentials do |cred| %>
      <% if field[:kind] == "password" %>
        <%= cred.password_field field[:key].to_sym, autocomplete: "new-password" %>
      <% elsif field[:kind] == "textarea" %>
        <%= cred.text_area field[:key].to_sym, value: field[:typed], rows: 4 %>
      <% elsif field[:kind] == "number" %>
        <%= cred.number_field field[:key].to_sym, value: field[:typed], min: 1, max: 50 %>
      <% elsif field[:kind] == "select" %>
        <%= cred.select field[:key].to_sym, field[:options], selected: field[:typed] %>
      <% else %>
        <%= cred.text_field field[:key].to_sym, value: field[:typed] %>
      <% end %>
    <% end %>
  <% end %>
<% end %>
"#,
        )
        .write(
            "test/models/wave12_test.rb",
            r#"require "test_helper"

class Wave12Test < ActionDispatch::IntegrationTest
  test "route param string ivar and nil-omitting query_suffix" do
    get "/workstreams/ops"
    assert_response :success
    assert_equal "/workstreams/ops|/items?empty=&tag=ops", response.body
  end

  test "params parity with file field" do
    board = Board.create!(name: "Main")
    patch "/boards/#{board.id}", params: { board: { name: "Renamed" } }
    assert_response :success
    data = JSON.parse(response.body)
    assert_equal false, data["has_template"]
    assert_equal true, data["has_key_name"]
    assert_equal false, data["includes_usage"]
    assert_nil data["usage_base"]
    assert_equal({ "name" => "Renamed" }, data["to_h"])
    assert_equal true, data["except_all_empty"]
    assert_equal false, data["except_all_present"]
  end

  test "dynamic form fields render without leaking stored hash credentials" do
    connector = Connector.create!(name: "Acme", credentials: { "api_key" => "SUPER_SECRET_KEY", "endpoint" => "STORED_URL" })
    get "/connectors/#{connector.id}/edit"
    assert_response :success
    body = response.body
    assert_includes body, 'for="connector_credentials_api_key"'
    assert_includes body, 'name="connector[credentials][api_key]"'
    assert_includes body, 'id="connector_credentials_api_key"'
    refute_includes body, "SUPER_SECRET_KEY"
    assert_includes body, 'name="connector[credentials][endpoint]"'
    assert_includes body, "https://example.test?a=1&amp;b=&lt;x&gt;"
    assert_includes body, 'name="connector[credentials][notes]"'
    assert_includes body, "&lt;tag&gt;</textarea>"
    assert_includes body, 'type="number"'
    assert_includes body, 'value="10"'
    assert_includes body, '<select'
    assert_includes body, 'selected="selected" value="safe"'
  end
end
"#,
        )
        .run_ruby(
            r##"
# 1. Attribute defaults from constants & expressions
l = Loop.new(name: "A")
raise "expected wip 2, got #{l.wip.inspect}" unless l.wip == 2
raise "expected mode rounds, got #{l.orchestration_mode.inspect}" unless l.orchestration_mode == "rounds"

# 2. Anonymous rest |*| in define_singleton_method and lambda
raise "define_singleton_method failed" unless TokenHelper.mark_busy(1, 2) == :busy_marked
raise "lambda rest failed" unless TokenHelper.run_lambda == :lambda_ok

# 3. Nullable belongs_to update! with record and nil variable
l.save!
c = Connector.create!(name: "Net")
l.set_network!(c)
raise "connector not saved: #{l.reload.connector_id.inspect}" unless l.reload.connector_id == c.id
nil_target = nil
l.set_network!(nil_target)
raise "connector not cleared" unless l.reload.connector_id.nil?

# 4. RouteHelpers query_suffix omits nil while ActionView::ViewHelpers.to_query preserves Rails behavior
require_relative "app/route_helpers"
suffix = RouteHelpers.query_suffix({ filter: nil, tag: "ops", empty: "" })
raise "bad query_suffix: #{suffix}" unless suffix == "?empty=&tag=ops"
raw_q = ActionView::ViewHelpers.to_query({ a: nil, b: "1" })
raise "to_query changed: #{raw_q}" unless raw_q == "a&b=1"

# 5. ActiveJob discard_on, retry_on, and enqueued deserialization
SampleJob::LOGGED.clear
SampleJob::RUNS.clear
SampleJob.perform_now("fatal")
raise "discard_on block missed: #{SampleJob::LOGGED.inspect}" unless SampleJob::LOGGED == ["[job] fatal: permanent failure"]

ActiveJob.enqueue_without_running
ActiveJob.clear_held
SampleJob.perform_now("transient")
raise "retry_on did not enqueue: #{ActiveJob::HELD_NAMES.inspect}" unless ActiveJob::HELD_NAMES == ["SampleJob"]

ActiveJob.clear_held
SampleJob::RUNS.clear
dead = Connector.create!(name: "Temp")
SampleJob.perform_later("sync", dead)
dead.destroy!
ActiveJob.perform_held(["SampleJob"])
raise "deleted record job was not discarded: #{SampleJob::RUNS.inspect}" unless SampleJob::RUNS.empty?

puts "wave12_ruby_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout.trim(), "wave12_ruby_ok");

    let test_run = emit_and_run::empty_app()
        .write(
            "config/application.rb",
            "module Wave12App\n  class Application < Rails::Application\n  end\nend\n",
        )
        .write(
            "config/environments/test.rb",
            r#"Rails.application.configure do
  config.action_dispatch.show_exceptions = :rescuable
end
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :connectors do |t|
    t.string :name
    t.text :credentials
  end

  create_table :tags do |t|
    t.string :name
  end

  create_table :boards do |t|
    t.string :name
    t.boolean :template, default: false
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/connector.rb",
            "class Connector < ApplicationRecord\n  serialize :credentials, coder: JSON\nend\n",
        )
        .write(
            "app/models/tag.rb",
            "class Tag < ApplicationRecord\nend\n",
        )
        .write(
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  has_one_attached :background_image\nend\n",
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :boards, only: [:update]
  resources :connectors, only: [:edit]
  get "/workstreams/:id", to: "workstreams#show", as: :workstream
  get "/items", to: "items#index", as: :items
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  def update
    @board = Board.find(params[:id])
    summary = {
      "has_template" => board_params.key?(:template),
      "has_key_name" => board_params.has_key?("name"),
      "includes_usage" => board_params.include?(:usage_base),
      "usage_base" => board_params[:usage_base],
      "to_h" => board_params.except(:background_image, :usage_base).to_h,
      "except_all_empty" => board_params.except(:name, :template, :usage_base, :background_image).empty?,
      "except_all_present" => board_params.except(:name, :template, :usage_base, :background_image).present?
    }
    render json: summary
  end

  private

  def board_params
    params.require(:board).permit(:name, :template, :usage_base, :background_image)
  end
end
"#,
        )
        .write(
            "app/controllers/workstreams_controller.rb",
            r##"class WorkstreamsController < ApplicationController
  def show
    @tag = params[:id].to_s
    @path = workstream_path(@tag)
    @query_url = items_path(filter: nil, tag: @tag, empty: "")
    render plain: "#{@path}|#{@query_url}"
  end
end
"##,
        )
        .write(
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  def index\n    render plain: 'ok'\n  end\nend\n",
        )
        .write(
            "app/controllers/connectors_controller.rb",
            r#"class ConnectorsController < ApplicationController
  def edit
    @connector = Connector.find(params[:id])
    @fields = [
      { key: "api_key", label: "API Key", kind: "password" },
      { key: "endpoint", label: "Endpoint", kind: "text", typed: "https://example.test?a=1&b=<x>" },
      { key: "notes", label: "Notes", kind: "textarea", typed: "line1\n<tag>" },
      { key: "limit", label: "Limit", kind: "number", typed: 10 },
      { key: "mode", label: "Mode", kind: "select", options: [["Fast", "fast"], ["Safe", "safe"]], typed: "safe" }
    ]
  end
end
"#,
        )
        .write(
            "app/views/connectors/edit.html.erb",
            r#"<%= form_with model: @connector, url: "/connectors/#{@connector.id}" do |form| %>
  <% @fields.each do |field| %>
    <%= form.label "credentials_#{field[:key]}", field[:label] %>
    <%= form.fields_for :credentials do |cred| %>
      <% if field[:kind] == "password" %>
        <%= cred.password_field field[:key].to_sym, autocomplete: "new-password" %>
      <% elsif field[:kind] == "textarea" %>
        <%= cred.text_area field[:key].to_sym, value: field[:typed], rows: 4 %>
      <% elsif field[:kind] == "number" %>
        <%= cred.number_field field[:key].to_sym, value: field[:typed], min: 1, max: 50 %>
      <% elsif field[:kind] == "select" %>
        <%= cred.select field[:key].to_sym, field[:options], selected: field[:typed] %>
      <% else %>
        <%= cred.text_field field[:key].to_sym, value: field[:typed] %>
      <% end %>
    <% end %>
  <% end %>
<% end %>
"#,
        )
        .write(
            "test/models/wave12_test.rb",
            r#"require "test_helper"

class Wave12Test < ActionDispatch::IntegrationTest
  test "route param string ivar and nil-omitting query_suffix" do
    get "/workstreams/ops"
    assert_response :success
    assert_equal "/workstreams/ops|/items?empty=&tag=ops", response.body
  end

  test "params parity with file field" do
    board = Board.create!(name: "Main")
    patch "/boards/#{board.id}", params: { board: { name: "Renamed" } }
    assert_response :success
    data = JSON.parse(response.body)
    assert_equal false, data["has_template"]
    assert_equal true, data["has_key_name"]
    assert_equal false, data["includes_usage"]
    assert_nil data["usage_base"]
    assert_equal({ "name" => "Renamed" }, data["to_h"])
    assert_equal true, data["except_all_empty"]
    assert_equal false, data["except_all_present"]
  end

  test "dynamic form fields render without leaking stored hash credentials" do
    connector = Connector.create!(name: "Acme", credentials: { "api_key" => "SUPER_SECRET_KEY", "endpoint" => "STORED_URL" })
    get "/connectors/#{connector.id}/edit"
    assert_response :success
    body = response.body
    assert_includes body, 'for="connector_credentials_api_key"'
    assert_includes body, 'name="connector[credentials][api_key]"'
    assert_includes body, 'id="connector_credentials_api_key"'
    refute_includes body, "SUPER_SECRET_KEY"
    assert_includes body, 'name="connector[credentials][endpoint]"'
    assert_includes body, "https://example.test?a=1&amp;b=&lt;x&gt;"
    assert_includes body, 'name="connector[credentials][notes]"'
    assert_includes body, "&lt;tag&gt;</textarea>"
    assert_includes body, 'type="number"'
    assert_includes body, 'value="10"'
    assert_includes body, '<select'
    assert_includes body, 'selected="selected" value="safe"'
  end
end
"#,
        )
        .run_test("test/models/wave12_test.rb");
    test_run.assert_passes();
}
