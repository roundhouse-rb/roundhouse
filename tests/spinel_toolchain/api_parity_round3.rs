//! The Spinel side of the Rails API parity fixes this file's siblings
//! test on CRuby, in one app and one `spin build`:
//!
//! * a 404 in a JSON request answers `{"status":404,"error":"Not Found"}`
//!   (`tests/json_not_found.rs`);
//! * `match "/", via: [...]` beside a `root` (`tests/match_root_via_verbs.rs`);
//! * `Relation#all` and `distinct(value)` (`tests/relation_all_distinct_value.rs`);
//! * `rescue_from` reaching `exception.cause` (`tests/rescue_from_cause.rs`);
//! * the health controller's JSON arm (`tests/rails_health_json.rs`);
//! * a jbuilder template whose action sets no ivar (`tests/jbuilder_action_without_ivar.rs`);
//! * `where(enum: CONSTANT)` (`tests/enum_where_constant_list.rs`);
//! * `json.merge!` (`tests/jbuilder_merge.rs`);
//! * an action defined in a concern (`tests/concern_action_dispatch.rs`).
//!
//! The dispatcher is the server's (`runtime/spinel/scaffold/main.rb`),
//! so it is a full `spin build`, not a `SPINEL_TESTS` entry.

use super::{emit_and_run, native_http};

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::API
end
"##)
        .write("app/controllers/sprocket_base_controller.rb", r##"class SprocketBaseController < ApplicationController
  class Missing < StandardError; end
  rescue_from Missing, with: :missing

  private

  def missing(e)
    render json: { error: e.message }, status: :unprocessable_entity
  end
end
"##)
        .write("app/controllers/concerns/sprocket_actions.rb", r##"module SprocketActions
  extend ActiveSupport::Concern

  def counts
    render json: { counts: Sprocket.count }
  end
end
"##)
        .write("app/controllers/errors_controller.rb", r##"class ErrorsController < ApplicationController
  def routing
    render json: { error: "No route matches [#{request.request_method}] #{request.path}" }, status: :not_found
  end
end
"##)
        .write("app/controllers/gizmos_controller.rb", r##"class GizmosController < ApplicationController
  def index; end

  def show; end
end
"##)
        .write("app/controllers/sprockets_controller.rb", r##"class SprocketsController < SprocketBaseController
  include SprocketActions

  ROLES = %i[admin owner].freeze

  def seed
    Sprocket.create!(name: "alpha", role: :admin, price: 3)
    Sprocket.create!(name: "beta", role: :member, price: 9)
    Sprocket.create!(name: "beta", role: :owner, price: 1)
    render plain: Sprocket.count.to_s
  end

  def raw_role
    sprocket = Sprocket.new(name: "raw", role: :admin)
    assigned = sprocket.role_before_type_cast.to_s
    sprocket.save!
    render plain: assigned + "|" + sprocket.role_before_type_cast.to_s
  end

  def normalized_stage
    Sprocket.create!(name: "stage", stage: "draft")
    sprocket = Sprocket.new(name: "n")
    sprocket.stage = "draft"
    render plain: sprocket.stage.to_s + "|" + Sprocket.where(stage: "draft").count.to_s
  end

  def permit_rows
    render json: { rows: params.require(:list).map { |item| item.permit(:name, :price) } }
  end

  def expect_rows
    rows = params.require(:list).map { it.expect(:name); it.permit(:name, :tags => []) }
    render json: { rows: rows }
  end

  def element_reads
    render json: { rows: params.require(:list).map { |item| [item[:name], item["name"], item.key?(:name), item.fetch(:price) { 0 }] } }
  end

  def show
    render json: { name: Sprocket.find(params[:id]).name }
  end

  def admins
    render json: { names: Sprocket.where(role: ROLES).order(:name).pluck(:name) }
  end

  def names
    render json: { names: Sprocket.distinct(:name).pluck(:name).sort }
  end

  def extra
    render json: { count: Sprocket.where(price: 0..).all.count }
  end

  def wrap
    raise Missing, "sprocket missing"
  rescue StandardError => e
    raise ArgumentError, "while handling: #{e.message}"
  end
end
"##)
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/sprocket.rb", r##"class Sprocket < ApplicationRecord
  enum :role, %i[member admin owner]
  enum :stage, { draft: 0, live: 1 }
  normalizes :stage, with: ->(v) { v == "draft" ? "live" : v }
end
"##)
        .write("app/views/gizmos/index.json.jbuilder", "json.ok true\n")
        .write("app/views/gizmos/show.json.jbuilder", "json.merge!({ kind: \"gizmo\", version: 2 })\njson.id 1\n")
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  root to: "rails/health#show"
  get "up" => "rails/health#show"
  resources :gizmos, only: %i[index show]
  get "/sprockets/seed", to: "sprockets#seed"
  get "/sprockets/admins", to: "sprockets#admins"
  get "/sprockets/names", to: "sprockets#names"
  get "/sprockets/raw_role", to: "sprockets#raw_role"
  get "/sprockets/normalized_stage", to: "sprockets#normalized_stage"
  get "/sprockets/extra", to: "sprockets#extra"
  post "/sprockets/permit_rows", to: "sprockets#permit_rows"
  post "/sprockets/expect_rows", to: "sprockets#expect_rows"
  post "/sprockets/element_reads", to: "sprockets#element_reads"
  get "/sprockets/counts", to: "sprockets#counts"
  post "/sprockets/wrap", to: "sprockets#wrap"
  resources :sprockets, only: %i[show]
  match "/", to: "errors#routing", via: %i[post delete]
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "sprockets", force: :cascade do |t|
    t.string "name"
    t.integer "role", default: 0, null: false
    t.integer "stage"
    t.integer "price", default: 0
  end
end
"##)
}

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn api_parity_round3_fixes_run_on_spinel() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    let json = [("Accept", "application/json")];

    let seed = server.get("/sprockets/seed");
    assert_eq!((seed.status, seed.body.as_str()), (200, "3"), "seed:\n{}", server.log());

    for path in ["/nope", "/nope.json", "/sprockets/99"] {
        let res = server.get_with_headers(path, &json);
        assert_eq!((res.status, res.body.as_str()), (404, r#"{"status":404,"error":"Not Found"}"#), "{path}:\n{}", server.log());
        assert_eq!(res.headers.get("content-type").map(String::as_str), Some("application/json; charset=UTF-8"), "{path}");
    }
    let html = server.get("/nope");
    assert_eq!((html.status, html.body.as_str()), (404, ""), "no public/404.html: {}", server.log());

    for verb in ["POST", "DELETE"] {
        let res = server.request(verb, "/", &[("Content-Type", "application/json")], "{}");
        assert_eq!(
            (res.status, res.body.clone()),
            (404, format!(r#"{{"error":"No route matches [{verb}] /"}}"#)),
            "{verb} /:\n{}",
            server.log()
        );
    }

    let names = server.get("/sprockets/names");
    assert_eq!(names.body, r#"{"names":["alpha","beta"]}"#, "distinct:\n{}", server.log());
    let extra = server.get("/sprockets/extra");
    assert_eq!(extra.body, r#"{"count":3}"#, "all:\n{}", server.log());

    let wrap = server.request("POST", "/sprockets/wrap", &[("Content-Type", "application/json")], "{}");
    assert_eq!((wrap.status, wrap.body.as_str()), (422, r#"{"error":"sprocket missing"}"#), "cause:\n{}", server.log());

    // #1989: each element of `params.require(:list)` is params (Rails 8.1.4).
    let json_ct = [("Content-Type", "application/json")];
    let rows = r#"{"list":[{"name":"a","price":3,"admin":true,"tags":["x"]},{"name":"b"}]}"#;
    let permit = server.request("POST", "/sprockets/permit_rows", &json_ct, rows);
    assert_eq!((permit.status, permit.body.as_str()), (200, r#"{"rows":[{"name":"a","price":3},{"name":"b"}]}"#), "element permit:\n{}", server.log());
    let expected = server.request("POST", "/sprockets/expect_rows", &json_ct, rows);
    assert_eq!((expected.status, expected.body.as_str()), (200, r#"{"rows":[{"name":"a","tags":["x"]},{"name":"b"}]}"#), "element expect:\n{}", server.log());
    let missing = server.request("POST", "/sprockets/expect_rows", &json_ct, r#"{"list":[{"name":"a"},{"price":3}]}"#);
    assert_eq!(missing.status, 400, "element expect, missing:\n{}", server.log());
    let nested = server.request("POST", "/sprockets/permit_rows", &json_ct, r#"{"list":[{"name":{"deep":1}}]}"#);
    assert_eq!((nested.status, nested.body.as_str()), (200, r#"{"rows":[{}]}"#), "nested value:\n{}", server.log());
    let reads = server.request("POST", "/sprockets/element_reads", &json_ct, rows);
    assert_eq!((reads.status, reads.body.as_str()), (200, r#"{"rows":[["a","a",true,3],["b","b",true,0]]}"#), "element reads:\n{}", server.log());

    let up = server.get("/up.json");
    assert!(
        up.status == 200 && up.body.starts_with(r#"{"status":"up","timestamp":""#),
        "health json: {} {}\n{}",
        up.status,
        up.body,
        server.log()
    );

    let index = server.get("/gizmos.json");
    assert_eq!(index.body, r#"{"ok":true}"#, "no-ivar template:\n{}", server.log());

    let admins = server.get("/sprockets/admins");
    assert_eq!(admins.body, r#"{"names":["alpha","beta"]}"#, "enum constant:\n{}", server.log());

    let merged = server.get("/gizmos/1.json");
    assert_eq!(merged.body, r#"{"kind":"gizmo","version":2,"id":1}"#, "merge!:\n{}", server.log());

    let counts = server.get("/sprockets/counts");
    assert_eq!((counts.status, counts.body.as_str()), (200, r#"{"counts":3}"#), "concern action:\n{}", server.log());
    // #1986: what was assigned, then the stored value (Rails 8.1.4). Last: it saves a row.
    let raw_role = server.get("/sprockets/raw_role");
    assert_eq!(raw_role.body, "admin|1", "raw role:\n{}", server.log());
    // #1993: the lambda gets the label, on a write and in a condition (Rails 8.1.4).
    let stage = server.get("/sprockets/normalized_stage");
    assert_eq!(stage.body, "live|1", "normalized enum:\n{}", server.log());
}
