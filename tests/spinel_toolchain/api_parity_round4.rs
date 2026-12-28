//! The Spinel side of the Rails API parity round 4 fixes this file's
//! siblings test on CRuby, in one app and one `spin build`:
//!
//! * an enum label mapped through the relation's own model
//!   (`tests/enum_model_column_mapping.rs`);
//! * `permit(...).reverse_merge(...)` in an action
//!   (`tests/params_reverse_merge_in_action.rs`);
//! * `request.filtered_parameters` (`tests/request_filtered_parameters.rs`),
//!   whose params and path parameters the server's dispatcher fills;
//! * `json.merge!` of a record's attributes (`tests/jbuilder_merge_attributes.rs`);
//! * safe navigation through rewritten chains (`tests/safe_nav_rewritten_chains.rs`).
//!
//! The dispatcher is the server's (`runtime/spinel/scaffold/main.rb`),
//! so it is a full `spin build`, not a `SPINEL_TESTS` entry.

use super::{emit_and_run, native_http};

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("config/application.rb", r##"require_relative "boot"
require "rails/all"

module Shop
  class Application < Rails::Application
    config.load_defaults 8.1
    config.api_only = true
  end
end
"##)
        .write("config/initializers/filter_parameter_logging.rb", "Rails.application.config.filter_parameters += [:passw, :name, /secret/]\n")
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::API
end
"##)
        .write("app/controllers/trinket_base_controller.rb", r##"class TrinketBaseController < ApplicationController
  rescue_from ActiveRecord::RecordInvalid, with: :unprocessable

  private

  def unprocessable(e)
    message = e.record&.errors&.full_messages&.first || e.message
    render json: { error: message }, status: :unprocessable_entity
  end
end
"##)
        .write("app/controllers/trinkets_controller.rb", r##"class TrinketsController < TrinketBaseController
  ROLES = %i[admin owner].freeze

  def seed
    alpha = Trinket.create!(name: "alpha", role: :admin, price: 3)
    Trinket.create!(name: "beta", role: :member, price: 9)
    Trinket.create!(name: "gamma", role: :owner, price: 1)
    Charm.create!(trinket_id: alpha.id, label: "g1", role: :guest)
    Charm.create!(trinket_id: alpha.id, label: "g2", role: :owner)
    render plain: Trinket.count.to_s
  end

  def admins
    render json: {
      listed: Trinket.where(role: ROLES).order(:name).pluck(:name),
      others: Trinket.where(price: 0..).where.not(role: :admin).order(:name).pluck(:name),
      charms: Charm.order(:label).where(role: :owner).pluck(:label)
    }
  end

  def staged
    attrs = params.require(:trinket).permit(:name, :price).reverse_merge(price: 7, role: :owner)
    trinket = Trinket.create!(attrs)
    render json: { name: trinket.name, price: trinket.price, role: trinket.role }
  end

  def filtered
    render json: { logged: request.filtered_parameters }
  end

  def config_filtered
    filtered = ActiveSupport::ParameterFilter.new(Rails.application.config.filter_parameters).filter(params)
    render plain: [filtered["password"], filtered["my_secret"], filtered["city"]].join("|")
  end

  def plural_kind
    value = params[:kind]
    permitted = params.permit(:kind).to_h
    from_hash = permitted[:kind]
    render plain: value.pluralize.capitalize + "|" + from_hash.pluralize.capitalize + "|" + value.pluralize(1) + "|" + value.pluralize
  end

  def inflected_kind
    value = params.permit(:kind).to_h[:kind]
    render json: { kinds: [inflected(value), inflected(JSON.parse(params[:payload])["kind"])] }
  end

  def inflected(value) = [value.humanize, value.titleize, value.underscore, value.camelize, value.dasherize].join("|")

  def plural_items
    rows = params.require(:items).map { it.permit(:category).to_h }
    rows.each { it[:category] = it["category"].pluralize.capitalize }
    raw = params[:items].map { it["category"].pluralize }
    render json: { items: rows, raw: raw }
  end

  def invalid
    Trinket.create!(name: nil)
    head :ok
  end

  def labels
    labels = Trinket.find_by(name: params[:name])&.charms&.where(role: :owner)&.pluck(:label)
    render json: { labels: labels, loaded: Charm.first.owner_loaded? }
  end

  def show
    @trinket = Trinket.find(params[:id])
  end
end
"##)
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/trinket.rb", r##"class Trinket < ApplicationRecord
  enum :role, %i[member admin owner]
  has_many :charms
  validates :name, presence: true
end
"##)
        .write("app/models/charm.rb", r##"class Charm < ApplicationRecord
  enum :role, %i[guest owner]
  belongs_to :trinket

  def owner_loaded?
    trinket&.association(:charms)&.loaded?
  end
end
"##)
        .write("app/views/trinkets/show.json.jbuilder", "json.merge!(@trinket.attributes.except(\"id\"))\njson.done true\n")
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  get "/trinkets/seed", to: "trinkets#seed"
  get "/trinkets/admins", to: "trinkets#admins"
  post "/trinkets/staged", to: "trinkets#staged"
  post "/trinkets/filtered", to: "trinkets#filtered"
  get "/trinkets/config_filtered", to: "trinkets#config_filtered"
  get "/trinkets/plural_kind", to: "trinkets#plural_kind"
  get "/trinkets/inflected_kind", to: "trinkets#inflected_kind"
  post "/trinkets/plural_items", to: "trinkets#plural_items"
  post "/trinkets/invalid", to: "trinkets#invalid"
  get "/trinkets/labels", to: "trinkets#labels"
  resources :trinkets, only: %i[show]
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "trinkets", force: :cascade do |t|
    t.string "name"
    t.integer "role", default: 0, null: false
    t.integer "price", default: 0
  end

  create_table "charms", force: :cascade do |t|
    t.integer "trinket_id", null: false
    t.string "label"
    t.integer "role", default: 0, null: false
  end
end
"##)
}

#[test]
#[ignore = "requires Spinel; run in its CI lane"]
fn api_parity_round4_fixes_run_on_spinel() {
    let tree = app().native_http_tree();
    let server = native_http::Server::start(&tree);
    let json = "application/json";

    let seed = server.get("/trinkets/seed");
    assert_eq!((seed.status, seed.body.as_str()), (200, "3"), "seed:\n{}", server.log());

    let admins = server.get("/trinkets/admins");
    assert_eq!(
        admins.body,
        r#"{"listed":["alpha","gamma"],"others":["beta","gamma"],"charms":["g2"]}"#,
        "enum by model:\n{}",
        server.log()
    );

    let staged = server.post("/trinkets/staged", json, r#"{"trinket":{"name":"delta"}}"#);
    assert_eq!(
        (staged.status, staged.body.as_str()),
        (200, r#"{"name":"delta","price":7,"role":"owner"}"#),
        "reverse_merge:\n{}",
        server.log()
    );

    let filtered = server.post("/trinkets/filtered", json, r#"{"trinket":{"name":"delta","password":"x","size":"3"}}"#);
    assert_eq!(
        filtered.body,
        r#"{"logged":{"trinket":{"name":"[FILTERED]","password":"[FILTERED]","size":"3"},"controller":"trinkets","action":"filtered"}}"#,
        "filtered_parameters:\n{}",
        server.log()
    );

    let invalid = server.post("/trinkets/invalid", json, "{}");
    assert_eq!(
        (invalid.status, invalid.body.as_str()),
        (422, r#"{"error":"Name can't be blank"}"#),
        "errors&.full_messages:\n{}",
        server.log()
    );

    let labels = server.get("/trinkets/labels?name=alpha");
    assert_eq!(labels.body, r#"{"labels":["g2"],"loaded":false}"#, "safe-nav chains:\n{}", server.log());
    let none = server.get("/trinkets/labels?name=none");
    assert_eq!(none.body, r#"{"labels":null,"loaded":false}"#, "safe-nav nil:\n{}", server.log());

    // `config.filter_parameters` read in an action (Rails 8.1.4).
    let config_filtered = server.get("/trinkets/config_filtered?password=a&my_secret=b&city=c");
    assert_eq!(config_filtered.body, "[FILTERED]|[FILTERED]|c", "config.filter_parameters:\n{}", server.log());

    // `String#pluralize` on a request value (Rails 8.1.4).
    for (kind, expected) in [
        ("status", "Statuses|Statuses|status|statuses"),
        // Rails' uncountables match at a word boundary.
        ("big%20fish", "Big fish|Big fish|big fish|big fish"),
        // Rails' rules keep what they capture and take the rest as written.
        ("CHILD", "Children|Children|CHILD|Children"),
        ("BUS", "Buses|Buses|BUS|BUses"),
    ] {
        let plural = server.get(&format!("/trinkets/plural_kind?kind={kind}"));
        assert_eq!(plural.body, expected, "pluralize {kind}:\n{}", server.log());
    }

    // The other String inflections on a value of no known type, and on a number, which has none (Rails 8.1.4).
    let inflected = server.get("/trinkets/inflected_kind?kind=big_fish&payload=%7B%22kind%22%3A%22RedCar%22%7D");
    assert_eq!(
        inflected.body,
        r#"{"kinds":["Big fish|Big Fish|big_fish|BigFish|big-fish","Redcar|Red Car|red_car|RedCar|RedCar"]}"#,
        "inflections:\n{}",
        server.log()
    );
    let number = server.get("/trinkets/inflected_kind?kind=big_fish&payload=%7B%22kind%22%3A5%7D");
    assert_eq!(number.status, 500, "humanize on a number: {}\n{}", number.body, server.log());

    // `String#pluralize` on a value read in a block over the request's list (Rails 8.1.4).
    let plural_items = server.post(
        "/trinkets/plural_items",
        json,
        r#"{"items":[{"category":"status"},{"category":"big fish"},{"category":"CHILD"}]}"#,
    );
    assert_eq!(
        (plural_items.status, plural_items.body.as_str()),
        (200, r#"{"items":[{"category":"Statuses"},{"category":"Big fish"},{"category":"Children"}],"raw":["statuses","big fish","Children"]}"#),
        "pluralize in a block:\n{}",
        server.log()
    );

    // A numeric value has no `pluralize` (Rails 8.1.4 answers 500).
    let numeric = server.post("/trinkets/plural_items", json, r#"{"items":[{"category":5}]}"#);
    assert_eq!(numeric.status, 500, "pluralize on a number: {}\n{}", numeric.body, server.log());

    let show = server.get("/trinkets/1.json");
    assert_eq!(
        show.body,
        r#"{"name":"alpha","role":"admin","price":3,"done":true}"#,
        "attributes merge:\n{}",
        server.log()
    );
}
