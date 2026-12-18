//! The app's own `config.middleware.use(Klass)` and
//! `config.middleware.insert_before(0, Klass)` in config/application.rb, of a
//! class the app itself defines: each middleware sits where Rails puts it
//! (`use` inside RequestId and before the routes, position 0 in front of the
//! static file server and RequestId).

use roundhouse::build_target::BuildTarget;

use super::emit_and_run;

const PROBE_USE: &str = r#"class ProbeUse
  def initialize(app)
    @app = app
  end

  def call(env)
    return [418, { "content-type" => "text/plain" }, ["use"]] if env["PATH_INFO"] == "/use"

    @app.call(env)
  end
end
"#;

const PROBE_GATE: &str = r#"class ProbeGate
  def initialize(app)
    @app = app
  end

  def call(env)
    path = env["PATH_INFO"]
    return [403, { "content-type" => "text/plain", "content-length" => "0" }, []] if path == "/gate" || path == "/robots.txt"
    return [200, { "x-listener" => env["roundhouse.listener"].to_s }, []] if path == "/listener"

    @app.call(env)
  end
end
"#;

const AUTOLOAD: &str = "    config.autoload_lib(ignore: %w[assets tasks])\n";

/// The blog with `ProbeUse` in lib/ and `lines` in its Application class body.
pub(crate) fn with_application_lines(overlay: emit_and_run::Overlay, lines: &str) -> emit_and_run::Overlay {
    overlay.write("lib/probe_use.rb", PROBE_USE).write("lib/probe_gate.rb", PROBE_GATE).edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}{lines}"))
}

const ASSERTIONS: &str = r#"
def hit(path)
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "REMOTE_ADDR" => "127.0.0.1",
          "HTTP_HOST" => "localhost", "rack.input" => StringIO.new("") }
  Main.run_rack(env)
end

status, headers, body = hit("/use")
raise "the middleware's own answer: #{status} #{body.inspect}" unless status == 418 && body == ["use"]
# Rails' RequestId sits outside the app's middleware: its own answer carries the id too.
raise "X-Request-Id #{headers.inspect}" if headers["x-request-id"].to_s.empty?
status, _headers, _body = hit("/articles")
raise "past the middleware: #{status}" unless status == 200
puts "app middleware passed"
"#;

#[test]
fn an_app_middleware_answers_as_in_rails() {
    let run = with_application_lines(emit_and_run::real_blog(), "    config.middleware.use ProbeUse\n").run_ruby(ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("app middleware passed"), "{}", run.stdout);
}

#[test]
fn the_spinel_tree_stacks_the_app_middleware() {
    let (tree, errors) =
        with_application_lines(emit_and_run::real_blog(), "    config.middleware.use ProbeUse\n").emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let stack = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    assert!(stack.contains("stack = ProbeUse.new(App.new)"), "{stack}");
}

/// The repro's app: no model, no view, one controller, and a
/// config/application.rb that only the middleware reader reads.
fn bare_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "config/application.rb",
            "require \"rails\"\nrequire \"action_controller/railtie\"\nrequire_relative \"../lib/probe_use\"\n\nmodule Probe\n  class Application < Rails::Application\n    config.load_defaults 8.1\n    config.middleware.use ProbeUse\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/pages\", to: \"pages#index\"\nend\n")
        .write("lib/probe_use.rb", PROBE_USE)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write(
            "app/controllers/pages_controller.rb",
            "class PagesController < ApplicationController\n  def index\n    render plain: \"pages\"\n  end\nend\n",
        )
}

#[test]
fn reading_the_middleware_registers_no_source_after_the_snapshot() {
    for (target, stacked) in [(BuildTarget::Ruby, "ProbeUse.new(app)"), (BuildTarget::Spinel, "stack = ProbeUse.new(App.new)")] {
        let (tree, _errors) = bare_app().emit(target);
        let stack = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
        assert!(stack.contains(stacked), "{target:?}: {stack}");
    }
}

// Not served over HTTP: as in rack_attack.rs, the emitted adapter runs on CRuby over a stand-in server.
#[test]
fn the_spinel_adapter_keeps_the_routes_cookies_when_the_middleware_copies_the_headers() {
    let (tree, errors) =
        with_application_lines(emit_and_run::real_blog(), "    config.middleware.use ProbeUse\n").emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let adapter = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb"))
        .expect("gem_middleware.rb")
        .replace("ProbeUse.new(App.new)", "Copy.new(App.new)");
    let script = format!(
        r#"{adapter}
module Tep
  def self.str_hash = {{}}
end
module ActionDispatch
  class Session
  end
  module Routing
    class RouteSet
      def self.finalize_app! = nil
    end
  end
end
Res = Struct.new(:status, :headers, :body, :file_path, :streaming, :set_cookies, :header_fields)
Req = Struct.new(:verb, :path, :raw_query, :remote_host, :http_version, :req_headers, :raw_body, :listener_transport)
ReqObj = Struct.new(:request_id, :env, :session)
module Main
  def self.dispatch_request(req, res, _obj)
    res.status = 200
    res.headers["x-routes"] = req.path
    res.body = +"routes body"
    res.set_cookies << "a=1"
  end
end
class Copy
  def initialize(app)
    @app = app
  end
  def call(env)
    status, headers, body = @app.call(env)
    case env["PATH_INFO"]
    when "/own" then [status, headers.merge("set-cookie" => "own=1"), body]
    else [status, headers.dup, body]
    end
  end
end
def run(path)
  res = Res.new(0, {{}}, +"", +"", false, [], [])
  GemMiddleware.dispatch(Req.new("GET", path, "", "127.0.0.1", "HTTP/1.1", {{}}, "", "tcp"), res, ReqObj.new("id", {{}}, {{}}))
  res
end
res = run("/copy")
raise "copy: #{{res.to_h}}" unless res.set_cookies == ["a=1"] && res.headers == {{ "x-routes" => "/copy" }}
res = run("/own")
raise "own: #{{res.to_h}}" unless res.set_cookies == ["own=1", "a=1"] && res.headers == {{ "x-routes" => "/own" }}
puts "cookies passed"
"#
    );
    let out = std::process::Command::new("ruby").args(["-e", &script]).output().expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("cookies passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

const OUTERMOST_ASSERTIONS: &str = r#"
require "rack"
app, = Rack::Builder.parse_file("config.ru")
get = ->(path) { app.call(Rack::MockRequest.env_for("http://localhost#{path}")) }

# In front of the static file server: the gate answers for a file under public/.
status, _headers, _body = get.("/robots.txt")
raise "public file: #{status}" unless status == 403
# In front of Rails' RequestId: the gate's own answer carries no request id.
status, headers, body = get.("/gate")
raise "gate: #{status} #{headers.inspect}" unless status == 403 && headers["x-request-id"].nil? && body.to_a.empty?
status, headers, _body = get.("/articles")
raise "past the gate: #{status} #{headers.inspect}" unless status == 200 && !headers["x-request-id"].to_s.empty?
puts "outermost app middleware passed"
"#;

#[test]
fn an_app_middleware_inserted_at_0_answers_in_front_of_the_static_files_and_request_id() {
    let run = with_application_lines(emit_and_run::real_blog(), "    config.middleware.insert_before 0, ProbeGate\n")
        .run_ruby(OUTERMOST_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("outermost app middleware passed"), "{}", run.stdout);
}

#[test]
fn the_spinel_tree_stacks_middleware_inserted_at_0_around_dispatch_app() {
    let lines = "    config.middleware.insert_before 0, ProbeGate\n    config.middleware.insert_before 0, ProbeUse\n";
    let (tree, errors) = with_application_lines(emit_and_run::real_blog(), lines).emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let stack = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    // A later insertion at 0 goes in front of an earlier one, as in Rails.
    assert!(stack.contains("@stack ||= ProbeUse.new(ProbeGate.new(Rest.new))"), "{stack}");
    let main = std::fs::read_to_string(tree.join("main.rb")).expect("main.rb");
    assert!(main.contains("unless RequestHooks.request_begin(req, res)\n      OutermostMiddleware.dispatch(req, res)\n"), "{main}");
}

// Not served over HTTP: the Spinel toolchain lane builds no tree with app middleware, so the emitted adapter runs on CRuby over a stand-in server.
#[test]
fn the_spinel_adapter_answers_from_the_middleware_inserted_at_0() {
    let (tree, errors) =
        with_application_lines(emit_and_run::real_blog(), "    config.middleware.insert_before 0, ProbeGate\n").emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let adapter = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    let script = format!(
        r#"{adapter}
{PROBE_GATE}
module Tep
  def self.str_hash = {{}}
end
Res = Struct.new(:status, :headers, :body, :file_path, :streaming, :set_cookies, :header_fields)
Req = Struct.new(:verb, :path, :raw_query, :remote_host, :http_version, :req_headers, :raw_body, :listener_transport)
module Main
  def self.dispatch_app(req, res)
    res.status = 200
    res.headers["x-request-id"] = "id"
    res.headers["x-app"] = req.path
    res.body = +""
    res.file_path = +"public/robots.txt" if req.path == "/robots.txt"
    res.file_path = +"public/icon.png" if req.path == "/icon.png"
  end
end
def run(path, listener = "tcp")
  res = Res.new(0, {{}}, +"", +"", false, [], [])
  fields = {{ "roundhouse.listener" => "unix" }}
  OutermostMiddleware.dispatch(Req.new("GET", path, "", "127.0.0.1", "HTTP/1.1", fields, "", listener), res)
  res
end
# The gate's own answer replaces the file the static server would send, and carries only its own headers.
res = run("/robots.txt")
raise "gate: #{{res.to_h}}" unless res.status == 403 && res.file_path == "" && res.body == "" && res.headers == {{ "content-type" => "text/plain", "content-length" => "0" }}
# Past the gate the rest of the stack answers as it would alone: the file is still sent.
res = run("/icon.png")
raise "file: #{{res.to_h}}" unless res.status == 200 && res.file_path == "public/icon.png" && res.headers["x-request-id"] == "id"
# The env names the listener that accepted the connection, as the env of the `use` stack does.
%w[unix tcp].each do |listener|
  res = run("/listener", listener)
  raise "listener #{{listener}}: #{{res.to_h}}" unless res.headers == {{ "x-listener" => listener }}
end
puts "outermost adapter passed"
"#
    );
    let out = std::process::Command::new("ruby").args(["-e", &script]).output().expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("outermost adapter passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

const PROBE_COPY: &str = r#"class ProbeCopy
  def initialize(app)
    @app = app
  end

  def call(env)
    status, headers, body = @app.call(env)
    return [status, headers.merge("x-copied" => "yes"), body] if env["PATH_INFO"] == "/copy"
    headers["set-cookie"] = ["a=1", "b=2"] if env["PATH_INFO"] == "/array"

    [status, headers, body]
  end
end
"#;

// Not served over HTTP, as the adapter test above: the emitted adapter runs on CRuby over a stand-in server.
#[test]
fn the_middleware_inserted_at_0_gets_the_session_cookie_and_a_copy_of_the_headers_keeps_it() {
    let (tree, errors) = with_application_lines(emit_and_run::real_blog(), "    config.middleware.insert_before 0, ProbeCopy\n")
        .write("lib/probe_copy.rb", PROBE_COPY)
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let adapter = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    let script = format!(
        r#"{adapter}
{PROBE_COPY}
module Tep
  def self.str_hash = {{}}
end
Res = Struct.new(:status, :headers, :body, :file_path, :streaming, :set_cookies, :header_fields)
Req = Struct.new(:verb, :path, :raw_query, :remote_host, :http_version, :req_headers, :raw_body, :listener_transport)
COOKIE = "_session=abc; path=/; HttpOnly; SameSite=Lax"
module Main
  # The session middleware's commit: the cookie is on the server's response, not in its headers.
  def self.dispatch_app(req, res)
    res.status = 200
    res.headers["x-request-id"] = "id"
    res.body = +"page"
    # As main.rb copies a controller's own `response.headers["set-cookie"]`.
    res.headers["set-cookie"] = "flash=1" if req.path == "/flash"
    res.set_cookies << COOKIE
  end
end
def run(path)
  res = Res.new(0, {{}}, +"", +"", false, [], [])
  OutermostMiddleware.dispatch(Req.new("GET", path, "", "127.0.0.1", "HTTP/1.1", {{}}, "", "tcp"), res)
  res
end
# A copy of the headers keeps the cookie, as a copy of Rails' headers does.
res = run("/copy")
raise "copy: #{{res.to_h}}" unless res.set_cookies == [COOKIE] && res.headers == {{ "x-request-id" => "id", "x-copied" => "yes" }} && res.body == "page"
# The same Hash handed back: the cookie once, and not left among the headers.
res = run("/articles")
raise "same: #{{res.to_h}}" unless res.set_cookies == [COOKIE] && res.headers == {{ "x-request-id" => "id" }} && res.body == "page"
# The same Hash with an Array of cookies the middleware set: one line each.
res = run("/array")
raise "array: #{{res.to_h}}" unless res.set_cookies == ["a=1", "b=2"] && res.headers == {{ "x-request-id" => "id" }}
# A controller's own Set-Cookie header is handed up with the session cookie, not replaced by it.
res = run("/flash")
raise "flash: #{{res.to_h}}" unless res.set_cookies == ["flash=1", COOKIE] && res.headers == {{ "x-request-id" => "id" }}
puts "outermost cookies passed"
"#
    );
    let out = std::process::Command::new("ruby").args(["-e", &script]).output().expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("outermost cookies passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

const PROBE_COOKIES: &str = r#"class ProbeCookies
  def initialize(app)
    @app = app
  end

  def call(env)
    status, headers, body = @app.call(env)
    cookies = headers["set-cookie"]
    headers["x-cookies"] = cookies.is_a?(Array) ? "Array:#{cookies.length}" : cookies.class.to_s
    [status, headers, body]
  end
end
"#;

const COOKIE_PAIRS: &str = r#"class CookiePairsController < ApplicationController
  def two
    cookies[:first] = "1"
    cookies[:second] = "2"
    render plain: "two"
  end

  def one
    cookies[:first] = "1"
    render plain: "one"
  end
end
"#;

/// The blog with `ProbeCookies` inserted at 0 and a controller that sets one cookie or two.
fn with_cookie_pairs() -> emit_and_run::Overlay {
    with_application_lines(emit_and_run::real_blog(), "    config.middleware.insert_before 0, ProbeCookies\n")
        .write("lib/probe_cookies.rb", PROBE_COOKIES)
        .write("app/controllers/cookie_pairs_controller.rb", COOKIE_PAIRS)
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"cookie_pairs/two\", to: \"cookie_pairs#two\"\n  get \"cookie_pairs/one\", to: \"cookie_pairs#one\"\n",
        )
}

const COOKIE_PAIRS_ASSERTIONS: &str = r#"
require "rack"
app, = Rack::Builder.parse_file("config.ru")
status, headers, _body = app.call(Rack::MockRequest.env_for("http://localhost/cookie_pairs/two"))
cookies = headers["set-cookie"]
raise "two: #{status} #{headers.inspect}" unless status == 200 && headers["x-cookies"] == "Array:2" && cookies.is_a?(Array) && cookies.length == 2
raise "two lines: #{cookies.inspect}" unless cookies[0].start_with?("first=1;") && cookies[1].start_with?("second=2;") && cookies.none? { |line| line.include?("\n") }
status, headers, _body = app.call(Rack::MockRequest.env_for("http://localhost/cookie_pairs/one"))
raise "one: #{status} #{headers.inspect}" unless status == 200 && ["String", "Array:1"].include?(headers["x-cookies"])
puts "outermost cookie pairs passed"
"#;

/// Rack 3 gives the middleware two or more cookies as an Array of Strings, one cookie each, never joined by "\n".
#[test]
fn the_middleware_inserted_at_0_gets_two_cookies_as_an_array() {
    let run = with_cookie_pairs().run_ruby(COOKIE_PAIRS_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("outermost cookie pairs passed"), "{}", run.stdout);
}

// Not served over HTTP, as the adapter tests above: the emitted adapter runs on CRuby over a stand-in server.
#[test]
fn the_spinel_adapter_hands_the_middleware_inserted_at_0_two_cookies_as_an_array() {
    let (tree, errors) = with_cookie_pairs().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let adapter = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    let script = format!(
        r#"{adapter}
{PROBE_COOKIES}
module Tep
  def self.str_hash = {{}}
end
Res = Struct.new(:status, :headers, :body, :file_path, :streaming, :set_cookies, :header_fields)
Req = Struct.new(:verb, :path, :raw_query, :remote_host, :http_version, :req_headers, :raw_body, :listener_transport)
module Main
  def self.dispatch_app(req, res)
    res.status = 200
    res.headers["x-request-id"] = "id"
    res.body = +"page"
    res.set_cookies << "first=1; path=/"
    res.set_cookies << "second=2; path=/" unless req.path == "/one"
  end
end
def run(path)
  res = Res.new(0, {{}}, +"", +"", false, [], [["link", "</a>"]])
  OutermostMiddleware.dispatch(Req.new("GET", path, "", "127.0.0.1", "HTTP/1.1", {{}}, "", "tcp"), res)
  res
end
# Two cookies: an Array inside the middleware, and one Set-Cookie line each on the server's response.
res = run("/two")
raise "two: #{{res.to_h}}" unless res.headers == {{ "x-request-id" => "id", "x-cookies" => "Array:2" }} && res.set_cookies == ["first=1; path=/", "second=2; path=/"]
# The app's repeated header fields stay with its own headers.
raise "fields: #{{res.to_h}}" unless res.header_fields == [["link", "</a>"]]
# One cookie: a String, as Rack::Response sets it.
res = run("/one")
raise "one: #{{res.to_h}}" unless res.headers["x-cookies"] == "String" && res.set_cookies == ["first=1; path=/"]
puts "outermost adapter cookie pairs passed"
"#
    );
    let out = std::process::Command::new("ruby").args(["-e", &script]).output().expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("outermost adapter cookie pairs passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

const OUTERMOST_AND_USE: &str = "    config.middleware.insert_before 0, ProbeGate\n    config.middleware.use ProbeUse\n";

/// The test harness's request through `OutermostMiddleware.around`: the gate at 0 answers first, then the `use` stack, then the routes.
const HARNESS_ASSERTIONS: &str = r#"
routed = []
harness = ->(path) { OutermostMiddleware.around({ "PATH_INFO" => path }) { |env| routed << env["PATH_INFO"]; [200, {}, ["routed"]] } }
status, _headers, body = harness.("/gate")
raise "gate: #{status} #{body.inspect}" unless status == 403 && body.to_a.empty? && routed.empty?
status, _headers, body = harness.("/use")
raise "use: #{status} #{body.inspect}" unless status == 418 && routed.empty?
status, _headers, body = harness.("/articles")
raise "routed: #{status} #{body.inspect} #{routed.inspect}" unless status == 200 && body == ["routed"] && routed == ["/articles"]
puts "outermost harness passed"
"#;

#[test]
fn the_test_harness_runs_its_request_through_the_middleware_inserted_at_0() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (tree, errors) = with_application_lines(emit_and_run::real_blog(), OUTERMOST_AND_USE).emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        let helper = std::fs::read_to_string(tree.join("test/test_helper.rb")).expect("test_helper.rb");
        assert!(helper.contains("    answered = OutermostMiddleware.around(rack_env) do |env|\n"), "{target:?}: {helper}");
    }
    let run = with_application_lines(emit_and_run::real_blog(), OUTERMOST_AND_USE)
        .run_ruby(&format!("require \"rack\"\nRack::Builder.parse_file(\"config.ru\")\n{HARNESS_ASSERTIONS}"));
    run.assert_passes();
    assert!(run.stdout.contains("outermost harness passed"), "{}", run.stdout);
}

// Not through a Spinel build: the toolchain lane builds no tree with app middleware, so the emitted stacks run on CRuby.
#[test]
fn the_spinel_test_harness_runs_its_request_through_the_middleware_inserted_at_0() {
    let (tree, errors) = with_application_lines(emit_and_run::real_blog(), OUTERMOST_AND_USE).emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let adapter = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    let script = format!(
        r#"{adapter}
{PROBE_GATE}
{PROBE_USE}
module Tep
  def self.str_hash = {{}}
end
module ActionDispatch
  module Routing
    class RouteSet
      def self.finalize_app! = nil
    end
  end
end
{HARNESS_ASSERTIONS}"#
    );
    let out = std::process::Command::new("ruby").args(["-e", &script]).output().expect("spawn ruby");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("outermost harness passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
}

const GATE_GEM: &str = "vendor/bundle/ruby/3.4.0/gems/gate_gem-0.1.0/lib";

/// Every `.rb` file under `dir`, read.
fn ruby_sources(dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
        let path = entry.path();
        if path.is_dir() {
            ruby_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rb") {
            out.push(std::fs::read_to_string(&path).unwrap_or_default());
        }
    }
}

// Not reached from the app's code: only the `insert_before 0` line names the gem's class, so the Spinel gem shake must keep it.
#[test]
fn a_source_gems_class_inserted_at_0_stays_in_the_spinel_tree() {
    let overlay = emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    gate_gem (0.1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  gate_gem\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write("roundhouse.yml", "extensions:\n  - config/roundhouse\n")
        .write("config/roundhouse/gems.yml", "source_gems:\n  - {gem: \"gate_gem\"}\n")
        .write(
            &format!("{GATE_GEM}/gate_gem.rb"),
            "module GateGem\n  class Outer\n    def initialize(app)\n      @app = app\n    end\n\n    def call(env)\n      @app.call(env)\n    end\n  end\nend\n",
        )
        .edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}    config.middleware.insert_before 0, GateGem::Outer\n"));
    let (tree, errors) = overlay.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let stack = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    assert!(stack.contains("@stack ||= GateGem::Outer.new(Rest.new)"), "{stack}");
    let mut sources = Vec::new();
    ruby_sources(&tree, &mut sources);
    let defines_outer = |text: &String| text.contains("class GateGem::Outer") || (text.contains("module GateGem") && text.contains("class Outer"));
    assert!(sources.iter().any(defines_outer), "no GateGem::Outer in the Spinel tree");
}

const CONF_GEM: &str = "vendor/bundle/ruby/3.4.0/gems/conf_gem-0.1.0/lib";

const CONF_GATE: &str = r#"module ConfGem
  class Gate
    attr_accessor :mode

    def initialize(app)
      @app = app
      @mode = "plain"
      yield self if block_given?
    end

    def call(env)
      return [200, { "x-mode" => @mode }, []] if env["PATH_INFO"] == "/mode"

      @app.call(env)
    end
  end
end
"#;

/// The app's Spinel tree with the source gem conf_gem and `line` in the Application's class body: its runtime/gem_middleware.rb, and every emitted .rb file.
fn conf_gem_tree(line: &str) -> (String, Vec<String>) {
    let overlay = emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    conf_gem (0.1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  conf_gem\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write("roundhouse.yml", "extensions:\n  - config/roundhouse\n")
        .write("config/roundhouse/gems.yml", "source_gems:\n  - {gem: \"conf_gem\"}\n")
        .write(&format!("{CONF_GEM}/conf_gem.rb"), CONF_GATE)
        .edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}{line}"));
    let (tree, errors) = overlay.emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let stack = std::fs::read_to_string(tree.join("runtime/gem_middleware.rb")).expect("gem_middleware.rb");
    let mut sources = Vec::new();
    let mut dirs = vec![tree.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|e| e == "rb") {
                sources.push(std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    (stack, sources)
}

// Not the class's existence alone: the gem shake may keep `initialize` and still drop its `yield self if block_given?`.
#[test]
fn a_source_gems_middleware_used_with_a_block_keeps_its_block_given_branch() {
    let (stack, sources) = conf_gem_tree("    config.middleware.use(ConfGem::Gate) { |gate| gate.mode = \"configured\" }\n");
    assert!(stack.contains("ConfGem::Gate.new("), "{stack}");
    let gate: Vec<&String> = sources.iter().filter(|text| text.contains("class Gate") || text.contains("class ConfGem::Gate")).collect();
    assert!(!gate.is_empty(), "no ConfGem::Gate in the Spinel tree");
    assert!(gate.iter().any(|text| text.contains("block_given?")), "the yield branch was dropped:\n{}", gate.iter().map(|t| t.as_str()).collect::<Vec<_>>().join("\n----\n"));
}

#[test]
fn a_source_gems_middleware_inserted_at_0_with_a_block_keeps_its_block_given_branch() {
    let (stack, sources) = conf_gem_tree("    config.middleware.insert_before(0, ConfGem::Gate) { |gate| gate.mode = \"configured\" }\n");
    assert!(stack.contains("ConfGem::Gate.new("), "{stack}");
    let gate: Vec<&String> = sources.iter().filter(|text| text.contains("class Gate") || text.contains("class ConfGem::Gate")).collect();
    assert!(!gate.is_empty(), "no ConfGem::Gate in the Spinel tree");
    assert!(gate.iter().any(|text| text.contains("block_given?")), "the yield branch was dropped:\n{}", gate.iter().map(|t| t.as_str()).collect::<Vec<_>>().join("\n----\n"));
}

/// request_store's middleware shape: the body handed up is wrapped in `Rack::BodyProxy`, whose block runs once the
/// server closes it (the rack gem's on the ruby family, `runtime/ruby/rack_body_proxy.rb` on Spinel).
const CLEARING: &str = r#"class Clearing
  def self.cleared
    @cleared || 0
  end

  def self.clear!
    @cleared = cleared + 1
  end

  def initialize(app)
    @app = app
  end

  def call(env)
    status, headers, body = @app.call(env)
    body = Rack::BodyProxy.new(body) do
      Clearing.clear!
    end
    [status, headers, body]
  end
end
"#;

#[test]
fn a_body_proxys_block_runs_when_the_body_is_closed() {
    let run = emit_and_run::real_blog()
        .write("lib/clearing.rb", CLEARING)
        .edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}    config.middleware.use Clearing\n"))
        .run_ruby(r#"
env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/articles", "QUERY_STRING" => "", "REMOTE_ADDR" => "127.0.0.1",
        "HTTP_HOST" => "localhost", "rack.input" => StringIO.new("") }
status, _headers, body = Main.run_rack(env)
before = Clearing.cleared
text = +""
body.each { |part| text << part }
body.close
body.close
raise "status #{status}, cleared #{before} then #{Clearing.cleared}" unless status == 200 && before == 0 && Clearing.cleared == 1 && text.include?("Articles")
puts "body proxy passed"
"#);
    run.assert_passes();
    assert!(run.stdout.contains("body proxy passed"), "{}", run.stdout);
}

#[test]
fn the_spinel_tree_carries_the_body_proxy_port() {
    let (tree, errors) = emit_and_run::real_blog()
        .write("lib/clearing.rb", CLEARING)
        .edit("config/application.rb", AUTOLOAD, &format!("{AUTOLOAD}    config.middleware.use Clearing\n"))
        .emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    let port = std::fs::read_to_string(tree.join("runtime/rack_body_proxy.rb")).expect("rack_body_proxy.rb");
    assert!(port.contains("class BodyProxy"), "{port}");
    // Loaded where the middleware names it, not only copied.
    let mut loaded = false;
    for entry in walk(&tree) {
        if entry.extension().is_some_and(|e| e == "rb")
            && std::fs::read_to_string(&entry).is_ok_and(|t| {
                t.contains("class Clearing")
                    && t.lines().any(|l| {
                        let l = l.trim_start();
                        (l.starts_with("require ") || l.starts_with("require_relative ")) && l.contains("rack_body_proxy")
                    })
            })
        {
            loaded = true;
        }
    }
    assert!(loaded, "no file naming Clearing requires runtime/rack_body_proxy");
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}
