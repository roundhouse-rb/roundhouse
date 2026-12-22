//! Regressions for four CRuby `--target ruby` runtime/lowering behaviors:
//!   1. Dynamic association `joins` / `left_outer_joins` with nested Hash/Array
//!      specs (`joins(card: :column)`) on relations whose model wasn't statically
//!      known at transpile time, backed by `_association_class_names` and
//!      `AssociationReflection#klass`.
//!   2. View route-helper calls passing a runtime query-options Hash
//!      (`link_to "Back", admin_connectors_path(back_params)`).
//!   3. Rails 8 `params.expect(...)` on CRuby controller param hashes for
//!      arbitrary hashes (`credentials: {}`), scalar arrays (`ids: []`),
//!      arrays of hashes (`steps: [STEP_FIELDS]`), non-ID bare scalars, and 400 refusal.
//!   4. `ActiveStorage.analyzers`, `ActiveStorage::Analyzer::NullAnalyzer`,
//!      `Blob#analyzed?` / `#analyze`, and mutable/mergeable `BlobMetadata`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_dynamic_joins_route_options_and_analyzers() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :columns do |t|
    t.string :name
    t.string :role
  end
  create_table :cards do |t|
    t.integer :column_id
    t.string :title
  end
  create_table :comments do |t|
    t.integer :card_id
    t.string :body
  end
  create_table :active_storage_blobs do |t|
    t.string :key, null: false
    t.string :filename, null: false
    t.string :content_type
    t.text :metadata
    t.string :service_name, null: false
    t.bigint :byte_size, null: false
    t.string :checksum
    t.datetime :created_at, null: false
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  namespace :admin do
    resources :connectors, only: %i[index new create]
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/column.rb",
            "class Column < ApplicationRecord\n  has_many :cards\nend\n",
        )
        .write(
            "app/models/card.rb",
            "class Card < ApplicationRecord\n  belongs_to :column\n  has_many :comments\nend\n",
        )
        .write(
            "app/models/comment.rb",
            r#"class Comment < ApplicationRecord
  belongs_to :card

  def self.dynamic_scope(rel)
    rel
  end

  def self.in_column_role(role)
    dynamic_scope(Comment.where("comments.id > 0")).joins(card: :column).where(columns: { role: role }).order(:id).pluck(:body)
  end
end
"#,
        )
        .write(
            "app/controllers/admin/connectors_controller.rb",
            r#"module Admin
  class ConnectorsController < ApplicationController
    helper_method :connectors_back_params

    def index
      render plain: "ok"
    end

    def new
    end

    def create
      given = params.expect(connector: [ :name, { access_entries: [] }, { credentials: {} } ])
      render json: {
        name: given[:name],
        entries: given[:access_entries],
        token: given[:credentials][:token]
      }
    end

    private

    def connectors_back_params
      out = {}
      out[:q] = params[:q] if params[:q].present?
      out[:tipo] = params[:tipo] if params[:tipo].present?
      out
    end
  end
end
"#,
        )
        .write(
            "app/views/admin/connectors/new.html.erb",
            r#"<%= link_to "Back", admin_connectors_path(connectors_back_params) %>"#,
        )
        .write(
            "test/controllers/connectors_controller_test.rb",
            r#"require "test_helper"

class ConnectorsControllerTest < ActionDispatch::IntegrationTest
  test "dynamic nested joins and AssociationReflection#klass" do
    done = Column.create!(name: "Done", role: "done")
    todo = Column.create!(name: "Todo", role: "work")
    c1 = Card.create!(column_id: done.id, title: "A")
    c2 = Card.create!(column_id: todo.id, title: "B")
    Comment.create!(card_id: c1.id, body: "shipped")
    Comment.create!(card_id: c2.id, body: "wip")

    assert_equal Card, Comment.reflect_on_association(:card).klass
    assert_equal Column, Card.reflect_on_association(:column).klass
    assert_equal [ "shipped" ], Comment.in_column_role("done")
    assert_equal [ "wip" ], Comment.in_column_role("work")
  end

  test "view route helper accepts runtime query hash" do
    get "/admin/connectors/new?q=hub&tipo=slack"
    assert_response :success
    assert_includes response.body, 'href="/admin/connectors?q=hub&amp;tipo=slack"'
  end

  test "params.expect handles multi-hash specs and 400 on missing" do
    post "/admin/connectors", params: {
      connector: {
        name: "HubSpot",
        access_entries: [ "a@example.com", "b@example.com" ],
        credentials: { token: "tok_123" },
        ignored: "drop"
      }
    }, as: :json
    assert_response :success
    body = JSON.parse(response.body)
    assert_equal "HubSpot", body["name"]
    assert_equal [ "a@example.com", "b@example.com" ], body["entries"]
    assert_equal "tok_123", body["token"]

    post "/admin/connectors", params: { connector: { ignored: "only" } }, as: :json
    assert_response :bad_request
  end

  test "ActiveStorage analyzers, NullAnalyzer, and Blob metadata/analyze" do
    blob = ActiveStorage::Blob.create_and_upload!(io: StringIO.new("hello"), filename: "hello.txt", content_type: "text/plain")
    analyzer = ActiveStorage.analyzers.detect { |a| a.accept?(blob) } || ActiveStorage::Analyzer::NullAnalyzer
    assert_equal ActiveStorage::Analyzer::NullAnalyzer, analyzer
    assert_equal false, analyzer.analyze_later?
    assert_equal true, blob.analyzed?

    blob.metadata = blob.metadata.merge(analyzed: false, custom: "v1")
    assert_equal false, blob.analyzed?
    assert_equal "v1", blob.metadata[:custom]
    blob.analyze
    assert_equal true, blob.analyzed?
    assert_equal "v1", blob.metadata["custom"]
  end
end
"#,
        )
        .run_test("test/controllers/connectors_controller_test.rb");

    run.assert_passes();
}

#[test]
fn cruby_params_expect_scalar_array_and_dynamic_nested_shapes() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\nend\n",
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  post "/payloads", to: "payloads#create"
  post "/payloads/strict_bang", to: "payloads#strict_bang"
  post "/payloads/permit_array", to: "payloads#permit_array"
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/payloads_controller.rb",
            r##"class PayloadsController < ApplicationController
  STEP_FIELDS = [ :label ].freeze

  def create
    board = params.expect(:board)
    ids = params.expect(ids: [])
    set = params.expect(set: [ :key, { steps: [ STEP_FIELDS ] } ])
    steps = set[:steps]
    labels = steps.is_a?(Hash) ? steps.keys.map { |k| "#{k}:#{steps[k][:label]}" } : steps.map { |s| s[:label] }
    render json: { board: board, ids: ids, key: set[:key], labels: labels }
  end

  def strict_bang
    board = params.expect!(:board)
    render json: { board: board }
  end

  def permit_array
    filtered = params.permit(items: [ :name ])
    render json: { items: filtered[:items] }
  end
end
"##,
        )
        .write(
            "test/controllers/payloads_controller_test.rb",
            r#"require "test_helper"

class PayloadsControllerTest < ActionDispatch::IntegrationTest
  test "params.expect handles non-ID scalars, empty scalar arrays, numeric-key hashes, and dynamic nested constant arrays" do
    post "/payloads", params: {
      board: "ops",
      ids: [ "1", "2" ],
      set: { key: "k1", steps: [ { label: "One", extra: "x" }, { label: "Two" } ] }
    }, as: :json
    assert_response :success
    payload = JSON.parse(response.body)
    assert_equal "ops", payload["board"]
    assert_equal [ "1", "2" ], payload["ids"]
    assert_equal "k1", payload["key"]
    assert_equal [ "One", "Two" ], payload["labels"]

    post "/payloads", params: {
      board: "ops",
      ids: [ "1" ],
      set: { key: "k2", steps: { "0" => { label: "Alpha", extra: "drop" } } }
    }, as: :json
    assert_response :success
    payload = JSON.parse(response.body)
    assert_equal [ "0:Alpha" ], payload["labels"]

    post "/payloads", params: { board: "" }, as: :json
    assert_response :bad_request

    post "/payloads", params: { board: "ops", ids: [] }, as: :json
    assert_response :bad_request
  end

  test "params.expect! raises ExpectedParameterMissing < ParameterMissing and bypasses default 400 mapping" do
    assert ActionController::ExpectedParameterMissing < ActionController::ParameterMissing
    assert_raises(ActionController::ExpectedParameterMissing) do
      post "/payloads/strict_bang", params: {}, as: :json
    end
  end

  test "params.permit retains filtered array of hashes while dropping unpermitted keys" do
    post "/payloads/permit_array", params: {
      items: [ { name: "One", extra: "drop" }, { name: "Two" } ]
    }, as: :json
    assert_response :success
    payload = JSON.parse(response.body)
    assert_equal [ { "name" => "One" }, { "name" => "Two" } ], payload["items"]
  end
end
"#,
        )
        .run_test("test/controllers/payloads_controller_test.rb");

    assert!(
        run.program_succeeded(),
        "expected emitted test program to pass:\n=== stdout ===\n{}\n=== stderr ===\n{}",
        run.stdout,
        run.stderr
    );
}
