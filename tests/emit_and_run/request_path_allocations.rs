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
renamed = Class.new(String) { def to_s = "actual" }.new("other")
names = [:title, "title", "articles", :"weird name", "a\"b", "\"", "", "héllo", "caf\xE9".dup.force_encoding("ISO-8859-1"), 42, nil, renamed]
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
jar = ActionController::CookieJar.new({})
jar[:a] = "x y"
jar[:b] = { value: "1", same_site: :strict, httponly: true, expires: Time.utc(2027, 1, 1), path: "/x" }
want = ["a=x+y; Path=/; SameSite=Lax; Secure", "b=1; Path=/x; Expires=Fri, 01 Jan 2027 00:00:00 GMT; HttpOnly; SameSite=Strict; Secure"]
raise jar.cookie_lines(true, "h").inspect unless jar.cookie_lines(true, "h") == want
n = objects { jar.cookie_lines(true, "h") }
raise "two cookies allocate #{n} objects, want at most 9" unless n <= 9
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
/// does for every spelling, an app's own `request_method` included.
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
req = ActionDispatch::Request.new({ "REQUEST_METHOD" => "POST" }, {})
req.define_singleton_method(:request_method) { "GET" }
raise "a request_method of the app's own is not asked" unless [req.get?, req.post?, req.head?] == [true, false, false]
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
