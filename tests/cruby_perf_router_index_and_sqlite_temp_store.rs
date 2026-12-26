//! Regression tests for CRuby indexed `ActionDispatch::Router.match_from`,
//! guarded single-pass dispatch in `Main.dispatch_core`, and SQLite
//! `PRAGMA temp_store=MEMORY` configuration in `db_cruby.rb`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :widgets do |t|
    t.string :name, null: false
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const WIDGET_MODEL: &str = "class Widget < ApplicationRecord\nend\n";

const ROUTES: &str = r#"Rails.application.routes.draw do
  root "widgets#index"
  get "/legacy_only", to: "widgets#legacy", constraints: ->(req) { req.format == :json }
  get "/legacy_only", to: "widgets#modern"
  get "/health", to: "widgets#health"
  get "/docs.md", to: "widgets#docs"
  get "/section/report", to: "widgets#report"
  get "/section/:id", to: "widgets#show", constraints: { id: /\d+/ }
  post "/rpc", to: "widgets#rpc"
  match "/ping", to: "widgets#ping", via: :all
  get "/manifest.json", to: "widgets#manifest"
end
"#;

const WIDGETS_CONTROLLER: &str = r#"class WidgetsController < ApplicationController
  skip_forgery_protection

  def index
    render plain: "root"
  end

  def legacy
    render plain: "legacy"
  end

  def modern
    render plain: "modern"
  end

  def health
    render plain: "ok"
  end

  def docs
    render plain: "md"
  end

  def report
    render plain: "report"
  end

  def show
    render plain: "widget:#{params[:id]}"
  end

  def rpc
    render plain: "rpc"
  end

  def ping
    render plain: "ping"
  end

  def manifest
    render plain: "manifest"
  end
end
"#;

#[test]
fn cruby_perf_router_index_guarded_dispatch_and_sqlite_temp_store() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/widget.rb", WIDGET_MODEL)
        .write("config/routes.rb", ROUTES)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("app/controllers/widgets_controller.rb", WIDGETS_CONTROLLER)
        .run_ruby_env(
            r##"
def check!(cond, msg)
  raise "ASSERTION FAILED: #{msg}" unless cond
end

def dispatch(verb, path, accept: "text/html")
  env = {
    "REQUEST_METHOD" => verb,
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "HTTP_ACCEPT" => accept,
    "HTTP_HOST" => "example.org",
  }
  Main.dispatch_core(env, StringIO.new(""))
end

# 1. Main.route_table is frozen so CRuby RouterIndex engages automatically.
check!(Main.route_table.frozen?, "expected Main.route_table to be frozen")

status, body = dispatch("GET", "/health")
check!(status == 200 && body == "ok", "GET /health => #{status} #{body.inspect}")

status, body = dispatch("HEAD", "/health")
check!(status == 200, "HEAD /health => #{status}")

status, body = dispatch("GET", "/section/report")
check!(status == 200 && body == "report", "GET /section/report => #{status} #{body.inspect}")

status, body = dispatch("GET", "/section/42")
check!(status == 200 && body == "widget:42", "GET /section/42 => #{status} #{body.inspect}")

status, body = dispatch("GET", "/docs.md")
check!(status == 200 && body == "md", "GET /docs.md => #{status} #{body.inspect}")

status, body = dispatch("GET", "/manifest.json")
check!(status == 200 && body == "manifest", "GET /manifest.json => #{status} #{body.inspect}")

status, body = dispatch("POST", "/rpc")
check!(status == 200 && body == "rpc", "POST /rpc => #{status} #{body.inspect}")

status, body = dispatch("DELETE", "/ping")
check!(status == 200 && body == "ping", "DELETE /ping => #{status} #{body.inspect}")

# 2. Guarded dispatch in Main.dispatch_core resumes from `first` without rescanning from 0.
starts = []
recording = true
ActionDispatch::Router.singleton_class.prepend(Module.new do
  define_method(:match_from) do |m, p, t, s|
    starts << s if recording
    super(m, p, t, s)
  end
end)
begin
  status, body = dispatch("GET", "/legacy_only", accept: "application/json")
  check!(status == 200 && body == "legacy", "guarded allow => #{status} #{body.inspect}")
  check!(starts == [0], "expected guarded hit on first route to call match_from once at 0, got #{starts.inspect}")

  starts.clear
  status, body = dispatch("GET", "/legacy_only", accept: "text/html")
  check!(status == 200 && body == "modern", "guarded fallthrough => #{status} #{body.inspect}")
  check!(starts.length == 2 && starts[0] == 0 && starts[1] > 0, "expected guard refusal to resume after matched index, got #{starts.inspect}")
ensure
  recording = false
end

# 3. Differential oracle: indexed frozen table vs unfrozen shared linear scan.
route_cls = ActionDispatch::Router::Route
table = [
  route_cls.new("GET", "/", :home, :index),
  route_cls.new("GET", "/*legacy_path", :redirects, :legacy, nil, "", "", 0, -1),
  route_cls.new("GET", "/section/:slug", :sections, :show),
  route_cls.new("GET", "/section/report", :sections, :report),
  route_cls.new("GET", "/section/report", :sections, :report_fallback),
  route_cls.new("GET", "/health", :health, :show),
  route_cls.new("POST", "/rpc", :rpc, :handle),
  route_cls.new("ANY", "/any_target", :any, :show),
  route_cls.new("HEAD", "/any_target", :any, :head_only),
  route_cls.new("ANY", "/any_only", :any, :only),
  route_cls.new("GET", "/docs.md", :docs, :raw),
  route_cls.new("GET", "/manifest.json", :pwa, :manifest),
  route_cls.new("GET", "/files/*rest", :files, :serve),
  route_cls.new("GET", "/slash/", :slash, :trailing),
  route_cls.new("GET", "/slash", :slash, :plain),
  route_cls.new("GET", "/dup", :dup, :first, nil, "", "", 0, -1),
  route_cls.new("GET", "/dup", :dup, :second),
  route_cls.new("GET", "/café", :utf8, :show),
  route_cls.new("GET", "/no_fmt/:id", :no_fmt, :show, nil, "", "6.format1.A"),
].freeze

unfrozen = table.dup
check!(!unfrozen.frozen?, "expected unfrozen copy for reference oracle")

cases = [
  ["GET", "/", 0],
  ["GET", "/", 1],
  ["GET", "", 0],
  ["GET", "//", 0],
  ["GET", "/health", 0],
  ["GET", "/health", 2],
  ["GET", "/health/", 2],
  ["GET", "/health.json", 2],
  ["GET", "/health.turbo_stream", 2],
  ["HEAD", "/health", 2],
  ["POST", "/rpc", 0],
  ["get", "/health", 2],
  [:get, "/health", 2],
  ["GET", "/section/report", 2],
  ["GET", "/section/report", 3],
  ["GET", "/section/report", 4],
  ["GET", "/section/alpha", 2],
  ["HEAD", "/any_target", 0],
  ["GET", "/any_target", 2],
  ["PROPFIND", "/any_target", 0],
  ["HEAD", "/any_only", 0],
  ["PROPFIND", "/any_only", 0],
  ["GET", "/docs.md", 2],
  ["GET", "/manifest.json", 2],
  ["HEAD", "/manifest.json", 2],
  ["GET", "/.css", 2],
  ["GET", ".json", 0],
  ["GET", "/foo.", 2],
  ["GET", "/foo..json", 2],
  ["GET", "/foo.json.", 2],
  ["GET", "/café", 2],
  ["GET", "/café.json", 2],
  ["GET", "/slash", 2],
  ["GET", "/slash/", 2],
  ["GET", "/dup", 2],
  ["GET", "/dup", 16],
  ["GET", "/no_fmt/123", 2],
  ["GET", "/no_fmt/123.json", 2],
  ["GET", "/files/a/b/c.txt", 2],
  ["GET", "/missing/path", 2],
]

cases.each do |verb, path, start|
  exp = ActionDispatch::Router.match_from(verb, path, unfrozen, start)
  got = ActionDispatch::Router.match_from(verb, path, table, start)
  if exp.nil?
    check!(got.nil?, "expected nil for #{verb} #{path} start=#{start}, got #{got.inspect}")
  else
    check!(!got.nil?, "expected match for #{verb} #{path} start=#{start}")
    check!(exp.controller == got.controller, "controller mismatch for #{verb} #{path} start=#{start}: #{exp.controller} vs #{got.controller}")
    check!(exp.action == got.action, "action mismatch for #{verb} #{path} start=#{start}: #{exp.action} vs #{got.action}")
    check!(exp.path_params == got.path_params, "params mismatch for #{verb} #{path} start=#{start}: #{exp.path_params.inspect} vs #{got.path_params.inspect}")
    check!(exp.req_format == got.req_format, "req_format mismatch for #{verb} #{path} start=#{start}")
    check!(exp.index == got.index, "index mismatch for #{verb} #{path} start=#{start}: #{exp.index} vs #{got.index}")
    check!(exp.guard == got.guard, "guard mismatch for #{verb} #{path} start=#{start}")
    check!(exp.defaults == got.defaults, "defaults mismatch for #{verb} #{path} start=#{start}")
  end
end

# Exact fast-path must return a fresh mutable path_params Hash per call.
m1 = ActionDispatch::Router.match_from("GET", "/health", table, 2)
m1.path_params["format"] = "html"
m2 = ActionDispatch::Router.match_from("GET", "/health", table, 2)
check!(m2.path_params == {}, "expected fresh path_params hash on exact fast-path hit")

# Root catch-all `/:path` (matching empty root) works identically when no `/` route precedes it.
catch_all_table = [route_cls.new("GET", "/:path", :pages, :show, nil, "", "4.path3.A*0")].freeze
catch_all_unfrozen = catch_all_table.dup
exp_root = ActionDispatch::Router.match_from("GET", "/", catch_all_unfrozen, 0)
got_root = ActionDispatch::Router.match_from("GET", "/", catch_all_table, 0)
check!(exp_root&.controller == got_root&.controller && exp_root&.path_params == got_root&.path_params, "root catch-all mismatch")

# Binary-search resumption across many guarded dynamic candidates (including past tail).
guarded_chain = (0...16).map { |i| route_cls.new("GET", "/:slug", :"c#{i}", :show, nil, "", "", i, -1) }.freeze
guarded_unfrozen = guarded_chain.dup
(0..18).each do |st|
  exp = ActionDispatch::Router.match_from("GET", "/item", guarded_unfrozen, st)
  got = ActionDispatch::Router.match_from("GET", "/item", guarded_chain, st)
  check!(exp&.controller == got&.controller && exp&.index == got&.index, "guarded chain mismatch at start=#{st}")
end

# 4. SQLite connections default PRAGMA temp_store to MEMORY (2) and allowlist ENV overrides.
val = ActiveRecord::Base.connection.select_value("PRAGMA temp_store")
check!(val.to_i == 2, "expected default PRAGMA temp_store=MEMORY (2), got #{val.inspect}")

orig_env = ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"]
begin
  ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"] = "FILE"
  c_file = Db.send(:open_connection)
  check!(c_file.get_first_value("PRAGMA temp_store").to_i == 1, "expected FILE (1)")
  c_file.close

  ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"] = "DEFAULT"
  c_def = Db.send(:open_connection)
  check!(c_def.get_first_value("PRAGMA temp_store").to_i == 0, "expected DEFAULT (0)")
  c_def.close

  ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"] = "INVALID; DROP TABLE widgets"
  c_safe = Db.send(:open_connection)
  check!(c_safe.get_first_value("PRAGMA temp_store").to_i == 2, "expected invalid override fallback to MEMORY (2)")
  c_safe.close
ensure
  ENV["ROUNDHOUSE_SQLITE_TEMP_STORE"] = orig_env
end

puts "ROUTER_INDEX_AND_TEMP_STORE_OK"
"##,
            &[("ROUNDHOUSE_SQLITE_TEMP_STORE", "")],
        );

    run.assert_passes();
    assert_eq!(run.stdout, "ROUTER_INDEX_AND_TEMP_STORE_OK\n");
}
