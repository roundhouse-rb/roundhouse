//! Wave 21c CRuby project-extras, stdlib, dynamic-load, PWA, and test-ingest parity (`--target ruby`).
//!
//! Covers:
//! 1. `OpenSSL::PKey::RSA.generate` typed in stdlib so test-class constants referencing it resolve.
//! 2. `Gem::Package::TarWriter` / `Gem::Package::TarReader` modeled in stdlib with auto `require "rubygems/package"`.
//! 3. `load PATH unless defined?(::Const); ::Const` preserving the runtime `defined?` guard and not
//!    stamping `Const` as unsupported, plus `emit_script_app_shims` forwarding `app/services/*` requires
//!    from carried scripts under `script/` to `app/models/*`.
//! 4. Top-level `load ... unless defined?(...)` statements in test files replayed on CRuby.
//! 5. Lazy controller constant references and sibling test-class constant references across split
//!    multi-class test files, with `$PROGRAM_NAME == __FILE__` guarding sibling-required autorun shims.
//! 6. `JobRegistry.locate` generated whenever the app has job plans so `ActiveJob::Arguments.deserialize`
//!    locates ActiveRecord models via GlobalID.
//! 7. Built-in Rails 8 `Rails::PwaController` (`rails/pwa#manifest` & `rails/pwa#service_worker`)
//!    bypassing `ApplicationController` auth walls and serving `manifest.json.erb` + `service-worker.js`.
//! 8. `carry_rails_root_joined_files` carrying safe literal `Rails.root.join(...)` files (`.gitignore`,
//!    SQLite `config/database.yml`, helper scripts) while skipping secret filenames and YAML files with
//!    hardcoded credentials.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const TAR_HELPER: &str = r##"require "stringio"
require "zlib"
require "rubygems/package"

class Wave21cTarHelper
  def self.round_trip(name, content)
    io = StringIO.new
    Gem::Package::TarWriter.new(io) do |tar|
      tar.add_file_simple(name, 0o644, content.bytesize) { |f| f.write(content) }
    end
    io.rewind
    out = {}
    Gem::Package::TarReader.new(io) do |tar|
      tar.each { |entry| out[entry.full_name] = entry.read }
    end
    out
  end
end
"##;

const GUARD_SERVICE: &str = r##"class Wave21cGuard
  def self.clean?(text)
    !text.include?("FORBIDDEN")
  end
end
"##;

const HOOK_SCRIPT: &str = r##"require_relative "../app/services/wave21c_guard"

module Wave21cDynamicHook
  def self.check(text)
    Wave21cGuard.clean?(text) ? "ok" : "rejected"
  end
end
"##;

const HOOK_CALLER: &str = r##"class Wave21cHookCaller
  HOOK = Rails.root.join("script/wave21c_hook").to_s

  def self.hook
    load HOOK unless defined?(::Wave21cDynamicHook)
    ::Wave21cDynamicHook
  end

  def self.verify(text)
    hook.check(text)
  end
end
"##;

const TOOL_SCRIPT: &str = r##"module Wave21cTool
  VERSION = "21c"

  def self.greet(name)
    "hello #{name} (#{VERSION})"
  end
end
"##;

const EXTRA_TOOL_RB: &str = r##"puts "extra-tool-ok"
"##;

const FEED_CONTROLLER: &str = r##"module Api
  module V1
    class Wave21cFeedController < ApplicationController
      FEED_LIMIT = 42

      def index
        render plain: "limit=#{FEED_LIMIT}"
      end
    end
  end
end
"##;

const WALL_CONTROLLER: &str = r##"class ApplicationController < ActionController::Base
  before_action :require_wall

  private

  def require_wall
    redirect_to "/blocked" if ENV["WAVE21C_WALL"] == "1"
  end
end
"##;

const PING_JOB: &str = r##"class Wave21cPingJob < ApplicationJob
  queue_as :default

  def perform(article)
    article.title
  end
end
"##;

const MANIFEST_ERB: &str = r##"<%= raw JSON.pretty_generate(name: "wave21c", display: "standalone", start_url: "/") %>
"##;

const SERVICE_WORKER_JS: &str = r##"// wave21c service worker
self.addEventListener("fetch", () => { /* /offline.html */ });
"##;

const ROUTES_RB: &str = r##"Rails.application.routes.draw do
  root "articles#index"
  resources :articles
  namespace :api do
    namespace :v1 do
      get "wave21c_feed" => "wave21c_feed#index"
    end
  end
  get "manifest" => "rails/pwa#manifest", as: :pwa_manifest
  get "service-worker" => "rails/pwa#service_worker", as: :pwa_service_worker
end
"##;

const SAFE_DATABASE_YML: &str = r##"default: &default
  adapter: sqlite3
  timeout: 5000

test:
  <<: *default
  database: storage/test.sqlite3
"##;

const SECRET_YAML: &str = r##"production:
  adapter: postgresql
  password: super-secret-literal
"##;

const QUOTED_FLOW_SECRET_YAML: &str = r##"production: {"password": "quoted-secret-literal"}
"##;

const MAIN_TEST: &str = r##"require "test_helper"

load Rails.root.join("script/wave21c_tool").to_s unless defined?(Wave21cTool)

class Wave21cParityTest < ActionDispatch::IntegrationTest
  RSA = OpenSSL::PKey::RSA.generate(1024).freeze
  PEM = RSA.to_pem.freeze
  LIMIT = Api::V1::Wave21cFeedController::FEED_LIMIT
  SHARED_TEMPLATE = "shared-from-base".freeze

  test "rsa constant and tar writer/reader stdlib work" do
    assert_includes PEM, "BEGIN"
    entries = Wave21cTarHelper.round_trip("hello.txt", "world")
    assert_equal({ "hello.txt" => "world" }, entries)
  end

  test "dynamic load guard and app/services shim work" do
    assert_equal "ok", Wave21cHookCaller.verify("clean text")
    assert_equal "rejected", Wave21cHookCaller.verify("FORBIDDEN text")
  end

  test "top-level load and lazy controller constant work" do
    assert_equal "hello world (21c)", Wave21cTool.greet("world")
    assert_equal 42, LIMIT
  end

  test "job registry locate deserializes model via global id" do
    article = Article.create!(title: "Deserialized", body: "long enough article body")
    serialized = ActiveJob::Arguments.serialize([ article ])
    restored = ActiveJob::Arguments.deserialize(serialized)
    assert_equal article.id, restored.first.id
  end

  test "built-in Rails::PwaController serves manifest and service worker past auth wall" do
    ENV["WAVE21C_WALL"] = "1"
    get "/manifest.json"
    assert_response :success
    data = JSON.parse(response.body)
    assert_equal "wave21c", data["name"]

    get "/service-worker.js"
    assert_response :success
    assert_equal "text/javascript", response.media_type
    assert_includes response.body, "/offline.html"
  ensure
    ENV.delete("WAVE21C_WALL")
  end

  test "safe Rails.root.join files are carried and secret files are excluded" do
    assert File.file?(Rails.root.join(".gitignore"))
    assert File.file?(Rails.root.join("config/database.yml"))
    assert File.file?(Rails.root.join("tools/extra_tool.rb"))
    assert_equal false, File.file?(Rails.root.join("config/secret_db.yml"))
    assert_equal false, File.file?(Rails.root.join("config/credentials.yml"))
  end
end

class Wave21cSiblingTest < ActionDispatch::IntegrationTest
  TEMPLATE = Wave21cParityTest::SHARED_TEMPLATE

  test "sibling split test class sees base constant" do
    assert_equal "shared-from-base", TEMPLATE
  end
end
"##;

#[test]
fn cruby_wave21c_project_and_test_parity() {
    let app = emit_and_run::real_blog()
        .write("config/routes.rb", ROUTES_RB)
        .write("config/database.yml", SAFE_DATABASE_YML)
        .write("config/secret_db.yml", SECRET_YAML)
        .write("config/credentials.yml", "key: nope\n")
        .write(".gitignore", "/tmp/*\n")
        .write("tools/extra_tool.rb", EXTRA_TOOL_RB)
        .write("script/wave21c_hook", HOOK_SCRIPT)
        .write("script/wave21c_tool", TOOL_SCRIPT)
        .write("app/services/wave21c_guard.rb", GUARD_SERVICE)
        .write("app/models/wave21c_tar_helper.rb", TAR_HELPER)
        .write("app/models/wave21c_hook_caller.rb", HOOK_CALLER)
        .write("app/jobs/wave21c_ping_job.rb", PING_JOB)
        .write("app/controllers/application_controller.rb", WALL_CONTROLLER)
        .write("app/controllers/api/v1/wave21c_feed_controller.rb", FEED_CONTROLLER)
        .write("app/views/pwa/manifest.json.erb", MANIFEST_ERB)
        .write("app/views/pwa/service-worker.js", SERVICE_WORKER_JS)
        .write("test/models/wave21c_parity_test.rb", MAIN_TEST);

    let run = app.run_tests(&[
        "test/models/wave21c_parity_test.rb",
        "test/models/wave21c_sibling_test.rb",
    ]);
    run.assert_passes();
    assert!(
        run.stdout.contains("Wave21cParityTest: 6 tests passed"),
        "expected all 6 main tests to execute, got:\n{}",
        run.stdout
    );
    assert!(
        run.stdout.contains("Wave21cSiblingTest: 1 tests passed"),
        "expected sibling test to execute, got:\n{}",
        run.stdout
    );
}

#[test]
fn cruby_wave21c_refuses_quoted_flow_credentials_in_database_yml() {
    let test = r##"require "test_helper"

class DatabaseSecretRefusalTest < ActiveSupport::TestCase
  test "quoted flow-mapping credentials in database.yml are not carried" do
    assert_equal false, File.file?(Rails.root.join("config/database.yml"))
  end
end
"##;
    let run = emit_and_run::real_blog()
        .write("config/database.yml", QUOTED_FLOW_SECRET_YAML)
        .write("test/models/database_secret_refusal_test.rb", test)
        .run_test("test/models/database_secret_refusal_test.rb");
    run.assert_passes();
    assert!(
        run.stdout.contains("DatabaseSecretRefusalTest: 1 tests passed"),
        "expected refusal test to execute, got:\n{}",
        run.stdout
    );
}
