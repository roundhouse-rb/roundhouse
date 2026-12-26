//! Tests for:
//! 1. `ActiveModel::Dirty#restore_attributes` (both 0-arg and selective attribute
//!    list) in analysis and the Ruby/Spinel runtime.
//! 2. `String#upcase_first` and `String#downcase_first` in analysis, lowering,
//!    and `ActiveSupport` runtime wrappers.
//! 3. `format: false` on `scope`, `namespace`, and `resources` route blocks.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::build_target::BuildTarget;
use roundhouse::diagnostic::Severity;
use roundhouse::expr::{Expr, ExprNode};
use roundhouse::lower::routes::flatten_routes;
use roundhouse::lower::segment_pattern::NEVER;

fn app_from_files(files: &[(&str, &str)]) -> roundhouse::App {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn error_messages(app: &roundhouse::App) -> Vec<String> {
    let mut msgs: Vec<String> = app
        .routes
        .diagnostics
        .iter()
        .chain(diagnose(app).iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    msgs.sort();
    msgs
}

fn has_call(expr: &Expr, const_name: &str, method_name: &str) -> bool {
    if let ExprNode::Send {
        recv: Some(r),
        method,
        ..
    } = &*expr.node
    {
        if method.as_str() == method_name {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some(const_name) {
                    return true;
                }
            }
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if has_call(c, const_name, method_name) {
            found = true;
        }
    });
    found
}

#[test]
fn restore_attributes_upcase_first_and_scope_format_false_analyze_cleanly() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
    t.string "token"
    t.string "title"
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  scope "github/repos/:owner/:repo", format: false,
        constraints: { owner: /[A-Za-z0-9-]+/, repo: /[A-Za-z0-9._-]+/ } do
    get "commit", to: "sites#show"
    get "raw", to: "sites#raw", format: "json"
  end
  namespace :api, format: false do
    root "sites#show"
    get "ping", to: "sites#show"
  end
  scope "/v2", format: false do
    root "sites#show"
  end
  resources :sites, only: [:show], format: false
  resources :posts, only: [:index], format: false, constraints: { format: /json/ } do
    collection do
      get "raw", to: "sites#raw", format: "json"
    end
  end
  resources :items, only: [:index], constraints: { format: /json/ }, format: false
end
"##,
        ),
        (
            "app/models/site.rb",
            r##"
class Site < ApplicationRecord
  def reset_some
    restore_attributes([:token])
  end

  def reset_all
    restore_attributes
  end
end
"##,
        ),
        (
            "app/controllers/sites_controller.rb",
            r##"
class SitesController < ApplicationController
  def show
    site = Site.find_by(slug: params[:repo].to_s)
    if site
      site.restore_attributes([:token])
      site.restore_attributes
    end
    label = "token inválido".upcase_first
    lower = "Token".downcase_first
    render plain: "#{label} / #{lower}"
  end

  def raw
    render json: { ok: true }
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected 0 errors for restore_attributes, upcase_first/downcase_first, and format: false"
    );

    let flat = flatten_routes(&app);
    let fmt_pattern = |path_needle: &str| {
        let route = flat
            .iter()
            .find(|r| r.path == path_needle)
            .unwrap_or_else(|| panic!("missing flattened route {path_needle}"));
        route
            .seg_patterns
            .iter()
            .find(|(k, _)| k == "format")
            .map(|(_, v)| v.clone())
    };

    assert_eq!(
        fmt_pattern("/github/repos/:owner/:repo/commit").as_deref(),
        Some(NEVER)
    );
    assert_ne!(
        fmt_pattern("/github/repos/:owner/:repo/raw").as_deref(),
        Some(NEVER),
        "explicit inner format: \"json\" should override outer format: false"
    );
    assert_eq!(fmt_pattern("/api").as_deref(), Some(NEVER));
    assert_eq!(fmt_pattern("/api/ping").as_deref(), Some(NEVER));
    assert_eq!(fmt_pattern("/v2").as_deref(), Some(NEVER));
    assert_eq!(fmt_pattern("/sites/:id").as_deref(), Some(NEVER));
    assert_eq!(fmt_pattern("/posts").as_deref(), Some(NEVER));
    assert_ne!(
        fmt_pattern("/posts/raw").as_deref(),
        Some(NEVER),
        "explicit inner format on resource route should still override resource format: false"
    );
    assert_eq!(fmt_pattern("/items").as_deref(), Some(NEVER));
}

#[test]
fn upcase_first_and_downcase_first_lower_to_active_support_runtime() {
    let mut app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/ping", to: "sites#show"
end
"##,
        ),
        (
            "app/models/formatter.rb",
            r##"
class Formatter
  def self.format_pair
    ["hello".upcase_first, "WORLD".downcase_first]
  end
end
"##,
        ),
        (
            "app/controllers/sites_controller.rb",
            r##"
class SitesController < ApplicationController
  def show
    render plain: Formatter.format_pair.join("/")
  end
end
"##,
        ),
    ]);

    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let formatter = app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "Formatter")
        .expect("lowered Formatter library class");
    let format_pair = formatter
        .methods
        .iter()
        .find(|m| m.name.as_str() == "format_pair")
        .expect("format_pair method");
    assert!(
        has_call(&format_pair.body, "ActiveSupport", "upcase_first"),
        "expected ActiveSupport.upcase_first call in lowered body"
    );
    assert!(
        has_call(&format_pair.body, "ActiveSupport", "downcase_first"),
        "expected ActiveSupport.downcase_first call in lowered body"
    );
}

#[test]
fn included_restore_attributes_override_is_not_hidden_by_seed() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
  end
end
"##,
        ),
        (
            "app/models/concerns/custom_restore.rb",
            r##"
module CustomRestore
  def restore_attributes
    41
  end
end
"##,
        ),
        (
            "app/models/site.rb",
            r##"
class Site < ApplicationRecord
  include CustomRestore

  def next_restore_count
    restore_attributes + 1
  end
end
"##,
        ),
    ]);
    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "included restore_attributes returning Integer must not be shadowed by Array[String] seed"
    );
}

#[test]
fn restore_attributes_unloaded_writes_and_root_format_false_emit_and_run() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
    t.string "token"
    t.string "title"
  end
end
"##,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\nend\n",
        )
        .write(
            "app/models/site.rb",
            r##"
class Site < ApplicationRecord
  def token=(val)
    if val.nil?
      self.title = nil if slug == "s-custom" || slug == "s-writer-nil"
      clear_attribute_changes([:title]) if slug == "s-clear-other"
      self.title = "side-effect" if slug == "s-dirty-other"
    end
    super
  end

  def title=(val)
    raise ArgumentError, "title cannot be nil" if val.nil? && slug == "s-raise"
    super
  end

  def self.upcase_empty
    "".freeze.upcase_first
  end

  def self.downcase_empty
    "".freeze.downcase_first
  end
end
"##,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/api/sites_controller.rb",
            r##"
module Api
  class SitesController < ApplicationController
    def index
      render plain: "api-root"
    end
  end
end
"##,
        )
        .write(
            "app/controllers/api/v1/sites_controller.rb",
            r##"
module Api
  module V1
    class SitesController < ApplicationController
      def index
        render plain: "api-v1-ping"
      end
    end
  end
end
"##,
        )
        .write(
            "app/controllers/api/v2/sites_controller.rb",
            r##"
module Api
  module V2
    class SitesController < ApplicationController
      def index
        render plain: "api-v2-ping"
      end
    end
  end
end
"##,
        )
        .write(
            "app/controllers/sites_controller.rb",
            r##"
class SitesController < ApplicationController
  def index
    render plain: "v2-root"
  end

  def ping
    render plain: "ping"
  end

  def feed
    render plain: "feed"
  end

  def sym_feed
    render plain: "sym-feed"
  end

  def nil_feed
    render plain: "nil-feed"
  end
end
"##,
        )
        .write(
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  root "sites#index", format: false
  namespace :api, format: false do
    root "sites#index"
    get "ping", to: "sites#index", constraints: { format: /json/ }
    get "sym_ping", to: "sites#index", format: :json
    get "rx_direct", to: "sites#index", format: /json/
    get "nil_ping", to: "sites#index", format: nil
    scope format: "json" do
      get "json_ping", to: "sites#index"
    end
    scope format: /json/ do
      get "rx_scope_ping", to: "sites#index"
    end
    namespace :v1, format: "json" do
      get "ping", to: "sites#index"
    end
    namespace :v2, format: /json/ do
      root "sites#index"
      get "ping", to: "sites#index"
    end
    scope constraints: { format: /json/ } do
      get "rx_ping", to: "sites#index"
    end
    resources :widgets, only: [:index], controller: "sites", format: /json/
  end
  scope "/v2", format: false do
    root "sites#index", as: :v2_root
    get "sym_ping", to: "sites#index", format: :json
    get "nil_ping", to: "sites#index", format: nil
  end
  constraints(->(_req) { true }) do
    scope "/guarded", format: false do
      root "sites#index", as: :guarded_root
    end
  end
  resources :sites, only: [:index], format: false do
    collection do
      get :ping, constraints: { format: /json/ }
      get :feed, format: "json"
      get :sym_feed, format: :json
      get :nil_feed, format: nil
    end
  end
end
"##,
        )
        .run_ruby(
            r##"
require "stringio"

# 1. Partial record selective restore_attributes keeps unloaded-write tracking intact
Site.create!(slug: "s1", token: "orig-tok", title: "orig-title")
partial = Site.select(:id, :slug).find_by!(slug: "s1")
partial.token = "draft"
partial.title = "keep"
restored = partial.restore_attributes([:token])
raise "expected restored == [:token], got #{restored.inspect}" unless restored == [:token]
unchanged_ret = partial.restore_attributes([:slug])
raise "expected unchanged selector [:slug], got #{unchanged_ret.inspect}" unless unchanged_ret == [:slug]
partial.token = nil
partial.save!
reloaded = Site.find_by!(slug: "s1")
raise "expected token nil after restore+nil write, got #{reloaded.token.inspect}" unless reloaded.token.nil?
raise "expected unselected title write to persist, got #{reloaded.title.inspect}" unless reloaded.title == "keep"

# 1b. Custom writer assigning nil to another unloaded column during restore_attributes persists
Site.create!(slug: "s-custom", token: "orig-tok", title: "orig-title")
partial_c = Site.select(:id, :slug).find_by!(slug: "s-custom")
partial_c.token = "draft"
partial_c.restore_attributes([:token])
partial_c.save!
reloaded_c = Site.find_by!(slug: "s-custom")
raise "expected custom writer's nil write to unloaded title to persist, got #{reloaded_c.title.inspect}" unless reloaded_c.title.nil?
raise "expected restored token to remain unchanged in DB, got #{reloaded_c.token.inspect}" unless reloaded_c.token == "orig-tok"

# 1c. Custom writer clearing an unselected unloaded-write marker is NOT undone
Site.create!(slug: "s-clear-other", token: "orig-tok", title: "orig-title")
partial_cl = Site.select(:id, :slug).find_by!(slug: "s-clear-other")
partial_cl.title = nil
partial_cl.token = "draft"
partial_cl.restore_attributes([:token])
partial_cl.save!
reloaded_cl = Site.find_by!(slug: "s-clear-other")
raise "expected cleared title marker NOT to overwrite DB with NULL, got #{reloaded_cl.title.inspect}" unless reloaded_cl.title == "orig-title"
raise "expected restored token unchanged in DB, got #{reloaded_cl.token.inspect}" unless reloaded_cl.token == "orig-tok"

# 1d. Custom writer assigning nil to an already-restored unloaded column stays readable and persists
Site.create!(slug: "s-writer-nil", token: "orig-tok", title: "orig-title")
partial_wn = Site.select(:id, :slug).find_by!(slug: "s-writer-nil")
partial_wn.title = "draft-title"
partial_wn.token = "draft-tok"
partial_wn.restore_attributes([:title, :token])
raise "expected title readable as nil after writer nil assign, got #{partial_wn.title.inspect}" unless partial_wn.title.nil?
partial_wn.save!
reloaded_wn = Site.find_by!(slug: "s-writer-nil")
raise "expected writer-assigned nil title to persist, got #{reloaded_wn.title.inspect}" unless reloaded_wn.title.nil?
raise "expected restored token unchanged in DB, got #{reloaded_wn.token.inspect}" unless reloaded_wn.token == "orig-tok"

# 1e. Restoring an earlier attribute that dirties a later initially-clean requested attribute still restores the later one
Site.create!(slug: "s-dirty-other", token: "orig-tok", title: "orig-title")
full_d = Site.find_by!(slug: "s-dirty-other")
full_d.token = "draft"
full_d.restore_attributes([:token, :title])
raise "expected side-effected title to also be restored, got #{full_d.title.inspect}" unless full_d.title == "orig-title"
raise "expected title not changed after restore, got #{full_d.changes_to_save.inspect}" if full_d.attribute_changed?("title")

# 1f. Later custom writer raising keeps earlier completed restoration re-unloaded and unfinished write pending
Site.create!(slug: "s-raise", token: "orig-tok", title: "orig-title")
partial_r = Site.select(:id, :slug).find_by!(slug: "s-raise")
partial_r.token = "draft-tok"
partial_r.title = "draft-title"
raised = false
begin
  partial_r.restore_attributes([:token, :title])
rescue ArgumentError
  raised = true
end
raise "expected ArgumentError from custom title=" unless raised
partial_r.token = nil
partial_r.save!
reloaded_r = Site.find_by!(slug: "s-raise")
raise "expected token nil write after rescued raise to persist, got #{reloaded_r.token.inspect}" unless reloaded_r.token.nil?
raise "expected unfinished title write to stay pending and persist, got #{reloaded_r.title.inspect}" unless reloaded_r.title == "draft-title"

# 2. Partial record 0-arg restore_attributes re-unloads written columns too
partial2 = Site.select(:id, :slug).find_by!(slug: "s1")
partial2.title = "draft2"
restored2 = partial2.restore_attributes
raise "expected restored2 == ['title'], got #{restored2.inspect}" unless restored2 == ["title"]
partial2.title = nil
partial2.save!
reloaded2 = Site.find_by!(slug: "s1")
raise "expected title nil after 0-arg restore+nil write, got #{reloaded2.title.inspect}" unless reloaded2.title.nil?

# 3. Root routes inside namespace/scope with format: false accept bare path, reject .json
s_ok, _h1, b_ok = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /api, got #{s_ok} #{b_ok.join.inspect}" unless s_ok == 200 && b_ok.join.strip == "api-root"
s_rej, _h2, _b_rej = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /api.json, got #{s_rej}" unless s_rej == 404

s_v2_ok, _h3, b_v2_ok = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/v2", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /v2, got #{s_v2_ok} #{b_v2_ok.join.inspect}" unless s_v2_ok == 200 && b_v2_ok.join.strip == "v2-root"
s_v2_rej, _h4, _b_v2_rej = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/v2.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /v2.json, got #{s_v2_rej}" unless s_v2_rej == 404

# 4. Direct root with format: false, and guarded scope root with format: false
s_root_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /, got #{s_root_ok}" unless s_root_ok == 200
s_root_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /.json, got #{s_root_rej}" unless s_root_rej == 404

s_guard_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/guarded", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /guarded, got #{s_guard_ok}" unless s_guard_ok == 200
s_guard_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/guarded.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /guarded.json, got #{s_guard_rej}" unless s_guard_rej == 404

# 5. Child constraints: { format: /json/ } must NOT override enclosing format: false,
#    while explicit child format: "json" DOES override it.
s_ping_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/sites/ping", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /sites/ping, got #{s_ping_ok}" unless s_ping_ok == 200
s_ping_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/sites/ping.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /sites/ping.json under format: false, got #{s_ping_rej}" unless s_ping_rej == 404
s_api_ping_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api/ping.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /api/ping.json under format: false, got #{s_api_ping_rej}" unless s_api_ping_rej == 404
s_feed_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/sites/feed.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /sites/feed.json with explicit format: 'json', got #{s_feed_ok}" unless s_feed_ok == 200
s_feed_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/sites/feed.xml", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /sites/feed.xml, got #{s_feed_rej}" unless s_feed_rej == 404

# 6. Child string/symbol/regex format overrides re-enable format inside format: false,
#    while child nil format and child regex scope constraint inherit format: false.
s_js_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api/json_ping.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /api/json_ping.json, got #{s_js_ok}" unless s_js_ok == 200
s_js_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api/json_ping.xml", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /api/json_ping.xml, got #{s_js_rej}" unless s_js_rej == 404
s_ns_ok, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api/v1/ping.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 200 for /api/v1/ping.json, got #{s_ns_ok}" unless s_ns_ok == 200
s_rx_rej, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/api/rx_ping.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
raise "expected 404 for /api/rx_ping.json under format: false, got #{s_rx_rej}" unless s_rx_rej == 404
for path in [
  "/api/sym_ping.json",
  "/api/rx_direct.json",
  "/api/rx_scope_ping.json",
  "/api/v2.json",
  "/api/v2/ping.json",
  "/api/widgets.json",
  "/v2/sym_ping.json",
  "/sites/sym_feed.json",
]
  st, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  raise "expected 200 for #{path} (explicit child format override), got #{st}" unless st == 200
end
for path in ["/api/nil_ping.json", "/v2/nil_ping.json", "/sites/nil_feed.json"]
  st, _, _ = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  raise "expected 404 for #{path} (nil format inherits parent format: false), got #{st}" unless st == 404
end

# 7. Frozen empty string returns unfrozen copy in upcase_first / downcase_first
raise "Site.upcase_empty should not be frozen" if Site.upcase_empty.frozen?
raise "Site.downcase_empty should not be frozen" if Site.downcase_empty.frozen?
raise "Inflector.upcase_first('') should not be frozen" if ActiveSupport::Inflector.upcase_first("".freeze).frozen?
raise "Inflector.downcase_first('') should not be frozen" if ActiveSupport::Inflector.downcase_first("".freeze).frozen?

puts "PASS"
"##,
        )
        .assert_passes();
}
