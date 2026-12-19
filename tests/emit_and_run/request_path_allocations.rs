//! Work the CRuby request path did per call that the answer does not need:
//! each test counts the objects one call allocates on the emitted tree and
//! checks that the answer is the shared body's (or Rails') for every shape
//! the call meets.

use super::emit_and_run;

/// The counting helper every script below starts with: objects per call,
/// the loop's own taken out, rounded so one object of the GC's own in a
/// thousand calls does not read as the method's.
const PER_CALL: &str = r#"
def per_call
  GC.disable
  before = GC.stat(:total_allocated_objects)
  1000.times { yield }
  after = GC.stat(:total_allocated_objects)
  GC.enable
  (after - before) / 1000.0
end
EMPTY = per_call {}
def objects(&block) = (per_call(&block) - EMPTY).round(2)
"#;

fn run(script: &str) {
    emit_and_run::real_blog().run_ruby(&format!("{PER_CALL}\n{script}\nputs \"ok\"\n")).assert_passes();
}

/// `SqliteAdapter.quote_column_name` is one String for an identifier with
/// no `"` inside, a Symbol's included, and the shared body's text and
/// encoding for every name.
#[test]
fn a_column_name_is_quoted_in_one_string() {
    run(r##"
# The shared body: the overlay's super, or the method itself where nothing overlays it.
quote = SqliteAdapter.method(:quote_column_name)
shared = quote.super_method || quote
names = [:title, "title", "articles", :"weird name", "a\"b", "\"", "", "héllo", "caf\xE9".dup.force_encoding("ISO-8859-1"), 42, nil]
names.each do |name|
  got = SqliteAdapter.quote_column_name(name)
  want = shared.call(name)
  raise "#{name.inspect}: #{got.inspect} #{got.encoding}, the shared body #{want.inspect} #{want.encoding}" unless got == want && got.encoding == want.encoding && !got.frozen?
end
symbol = :title
string = "title"
n = objects { SqliteAdapter.quote_column_name(symbol) }
raise "quoting the Symbol :title allocates #{n} objects, want 1" unless n == 1
n = objects { SqliteAdapter.quote_column_name(string) }
raise "quoting \"title\" allocates #{n} objects, want 1" unless n == 1
"##);
}

/// `Rails.env` is one object per environment while the name stays, and
/// answers a name set later at once.
#[test]
fn rails_env_is_one_object_per_environment() {
    run(r##"
env = Rails.env
raise "Rails.env is #{env.inspect}, want test" unless env.test? && env == "test" && "test" == env
raise "Rails.env is a new object on each call" unless Rails.env.equal?(env)
n = objects { Rails.env }
raise "Rails.env allocates #{n} objects per call, want 0" unless n == 0
original = Rails.env_name
begin
  Rails.env_name = "production"
  raise "after env_name = production, Rails.env is #{Rails.env.inspect}" unless Rails.env.production? && !Rails.env.local?
  Rails.env_name = "staging"
  raise "after env_name = staging, Rails.env is #{Rails.env.inspect}" unless Rails.env.to_s == "staging" && !Rails.env.production?
  Rails.env_name = nil
  raise "with no env_name, Rails.env is #{Rails.env.inspect}, want development" unless Rails.env.development?
ensure
  Rails.env_name = original
end
raise "Rails.env did not come back to test" unless Rails.env.test?
# An `env` defined later (a test's stub) replaces this one, as it would the shared body.
kept = Rails.singleton_class.instance_method(:env)
Rails.define_singleton_method(:env) { "stubbed" }
raise "a Rails.env defined later is not the one answered" unless Rails.env == "stubbed"
Rails.singleton_class.define_method(:env, kept)
raise "Rails.env did not come back after the stub" unless Rails.env.test?
"##);
}

/// The Content-Security-Policy header is one buffer, the shared body's
/// text for a policy with several directives, a dynamic source and a nonce.
#[test]
fn the_csp_header_is_built_in_one_string() {
    run(r##"
policy = ActionDispatch::ContentSecurityPolicy.new
policy.set_directive("default-src", ["'self'"])
policy.set_directive("script-src", ["'self'", "https://cdn.example"])
policy.set_directive("object-src", ["'none'"])
policy.set_directive("img-src", [])
# A source the controller answers (`ContentSecurityPolicy.dynamic_source(0)`, which this tree does not carry).
policy.set_directive("connect-src", ["'self'", "{csp-source:0}"])
controller = Object.new
def controller.content_security_policy_source(index) = "https://dynamic-#{index}.example"
# The shared body: the overlay's super, or the method itself where nothing overlays it.
build_in = ActionDispatch::ContentSecurityPolicy.instance_method(:build_in)
shared = build_in.super_method || build_in
[nil, controller].product([[nil, []], ["abc123", ["script-src"]], ["n0nce", ["script-src", "default-src"]], [nil, ["script-src"]]]).each do |ctl, (nonce, directives)|
  got = policy.build_in(ctl, nonce, directives)
  want = shared.bind_call(policy, ctl, nonce, directives)
  raise "#{ctl.inspect} nonce #{nonce.inspect} #{directives.inspect}: #{got.inspect}, the shared body #{want.inspect}" unless got == want && got.encoding == want.encoding
end
raise "the dynamic source was not resolved" unless policy.build_in(controller, nil, []).include?("connect-src 'self' https://dynamic-0.example")
raised = lambda do |callable|
  callable.call
  nil
rescue StandardError => e
  e.class
end
raise "an Integer nonce: #{raised.(-> { policy.build_in(nil, 7, ["script-src"]) }).inspect}, the shared body #{raised.(-> { shared.bind_call(policy, nil, 7, ["script-src"]) }).inspect}" unless raised.(-> { policy.build_in(nil, 7, ["script-src"]) }) == TypeError && raised.(-> { shared.bind_call(policy, nil, 7, ["script-src"]) }) == TypeError
raise "an empty policy built #{ActionDispatch::ContentSecurityPolicy.new.build_in(nil, nil, []).inspect}" unless ActionDispatch::ContentSecurityPolicy.new.build_in(nil, nil, []) == ""
n = objects { policy.build_in(nil, "abc123", ["script-src"]) }
want = (per_call { shared.bind_call(policy, nil, "abc123", ["script-src"]) } - EMPTY).round(2)
raise "building a five-directive header allocates #{n} objects, want 12 fewer than the shared body's #{want}" unless n <= want - 12
"##);
}

/// A Set-Cookie line is one String per cookie, every attribute as before.
#[test]
fn a_set_cookie_line_is_one_string() {
    run(r##"
env = { "HTTPS" => "on", "rack.url_scheme" => "https" }
answer = lambda do |cookies, secure, samesite, httponly, expires|
  [200, "body", "text/html", nil, cookies, {}, secure, samesite, httponly, expires]
end
cases = [
  [{ "a" => "1" }, {}, {}, {}, {}, ["a=1; Path=/; HttpOnly; SameSite=Lax; Secure"]],
  [{ "a" => "x y" }, {}, { "a" => "Strict" }, { "a" => false }, { "a" => "Fri, 01 Jan 2027 00:00:00 GMT" }, ["a=x%20y; Path=/; SameSite=Strict; Expires=Fri, 01 Jan 2027 00:00:00 GMT; Secure"]],
  [{ "gone" => nil }, {}, {}, {}, {}, ["gone=; Path=/; Max-Age=0"]],
]
cases.each do |cookies, secure, samesite, httponly, expires, want|
  _, headers, = Main.rack_response(env, answer.(cookies, secure, samesite, httponly, expires))
  raise "#{cookies.inspect}: #{headers["set-cookie"].inspect}, want #{want.inspect}" unless headers["set-cookie"] == want
end
plain = { "HTTPS" => "off", "rack.url_scheme" => "http" }
_, headers, = Main.rack_response(plain, answer.({ "a" => "1" }, {}, { "a" => "None" }, {}, { "a" => 1798761600 }))
raise "SameSite=None: #{headers["set-cookie"].inspect}" unless headers["set-cookie"] == ["a=1; Path=/; HttpOnly; SameSite=None; Expires=1798761600; Secure"]
_, headers, = Main.rack_response(plain, answer.({ "a" => "1", "b" => "2" }, { "a" => true }, {}, {}, {}))
raise "a secure cookie over http: #{headers["set-cookie"].inspect}" unless headers["set-cookie"] == ["a=1; Path=/; HttpOnly; SameSite=Lax; Secure", "b=2; Path=/; HttpOnly; SameSite=Lax"]
two = answer.({ "a" => "1", "b" => "2" }, {}, {}, {}, { "b" => "Fri, 01 Jan 2027 00:00:00 GMT" })
n = objects { Main.rack_response(env, two) }
raise "a response with two cookies allocates #{n} objects, want at most 9" unless n <= 9
"##);
}

/// A cookie written under a Symbol key spells the key once.
#[test]
fn a_cookie_write_spells_its_key_once() {
    run(r##"
jar = ActionController::CookieJar.new({})
jar.raw_set(:last_room, 7)
raise "the jar holds #{jar.raw(:last_room).inspect}" unless jar.raw(:last_room) == "7" && jar.raw("last_room") == "7"
jar.delete(:last_room)
raise "a deleted cookie is not deleted" unless jar.deleted?(:last_room) && jar.deleted?("last_room")
jar.raw_set(:last_room, "8")
raise "a write after a delete reads #{jar.raw(:last_room).inspect}" unless jar.raw(:last_room) == "8"
raise "a cookie written after its delete is still deleted" if jar.deleted?(:last_room) || jar.deleted?("last_room")
value = "9"
n = objects { jar.raw_set(:last_room, value) }
raise "writing a cookie under a Symbol key allocates #{n} objects, want 1" unless n == 1
"##);
}

/// `get?`, `post?` and `head?` copy no verb, and answer as `request_method`
/// does for every spelling.
#[test]
fn a_request_verb_is_compared_without_a_copy() {
    run(r##"
[["GET", true, false, false], ["get", true, false, false], ["POST", false, true, false], ["HEAD", false, false, true],
 ["head", false, false, true], ["PATCH", false, false, false], [nil, true, false, false]].each do |verb, get, post, head|
  req = ActionDispatch::Request.new(verb.nil? ? {} : { "REQUEST_METHOD" => verb }, {})
  got = [req.get?, req.post?, req.head?]
  want = [req.request_method == "GET", req.request_method == "POST", req.request_method == "HEAD"]
  raise "#{verb.inspect}: get/post/head #{got.inspect}, request_method says #{want.inspect}" unless got == want && got == [get, post, head]
end
req = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET" }, {})
n = objects { req.get? || req.head? }
raise "get? || head? allocates #{n} objects, want 0" unless n == 0
"##);
}

/// `request.headers` is one object per request, as Rails keeps it, reading
/// and writing the request's env.
#[test]
fn request_headers_is_one_object_per_request() {
    run(r##"
env = { "HTTP_ACCEPT_ENCODING" => "gzip", "REQUEST_METHOD" => "GET" }
req = ActionDispatch::Request.new(env, {})
raise "request.headers is a new object on each call" unless req.headers.equal?(req.headers)
raise "headers read #{req.headers["Accept-Encoding"].inspect}" unless req.headers["Accept-Encoding"] == "gzip"
req.headers["X-Route"] = "a"
raise "a header written through headers is not in the env" unless req.env["HTTP_X_ROUTE"] == "a"
req.env["HTTP_X_LATER"] = "b"
raise "an env written after the first read is not seen through headers" unless req.headers["X-Later"] == "b"
other = ActionDispatch::Request.new({ "HTTP_ACCEPT_ENCODING" => "br" }, {})
raise "two requests share their headers" if other.headers.equal?(req.headers) || other.headers["Accept-Encoding"] != "br"
n = objects { req.headers }
raise "request.headers allocates #{n} objects per call, want 0" unless n == 0
"##);
}
