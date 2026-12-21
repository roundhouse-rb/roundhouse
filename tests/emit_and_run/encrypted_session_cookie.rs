//! Rails' encrypted session cookie on the CRuby overlay: the shared
//! contract in `support/encrypted_session_cookie.rs`, driven through the
//! overlay's own Rack entry (`Main.run_rack`) and its `/cable` identity
//! check (`Cable.identify`, whose nil `config.ru` answers with 401). The
//! native twin is `spinel_toolchain/encrypted_session_cookie.rs`.

#[path = "../support/prerequisite.rs"]
mod prerequisite;
use super::encrypted_session_cookie_contract as contract;

/// A sign-in-like action writes the session, an Action Cable connection
/// reads it through `cookies.encrypted[session_options[:key]]` and
/// accepts the handshake, the flash rides in the session and shows once,
/// and a session cookie Rails minted reads here; Rails reads the one
/// written here as the same Hash, value types and flash included.
#[test]
fn the_session_cookie_is_rails_encrypted_cookie_store() {
    let run = contract::overlay().run_ruby(&ruby_script());
    run.assert_passes();
    let (transcript, written) = run
        .stdout
        .split_once("RAW=")
        .unwrap_or_else(|| panic!("no RAW= line\nstdout:\n{}\nstderr:\n{}", run.stdout, run.stderr));
    assert_eq!(transcript, contract::EXPECTED, "stderr:\n{}", run.stderr);
    if !contract::rails_available() {
        prerequisite::missing("ruby with railties and actionpack 8.1, for the Rails read");
        return;
    }
    let rails = contract::rails_reads(written.trim());
    assert_eq!(contract::mask_session_id(&rails), contract::RAILS_READS, "Rails read: {rails}");
}

/// The session cookie's line goes on the response without copying its
/// headers or the request's: the Set-Cookie header is found by comparing
/// each name where it is, not by lowering a copy of every name (with or
/// without a cookie already set), and a request with no
/// `X-Forwarded-Proto` is not split and lowered to learn it is not https.
/// A Rack 2 `Set-Cookie` key from a middleware still gets the line, the
/// first of two spellings as before, and a proxy's https still marks it
/// Secure.
#[test]
fn the_session_cookie_is_committed_without_copying_header_names() {
    super::emit_and_run::real_blog()
        .run_ruby(
            r##"
name = Rails.application.session_cookie_key
commit = lambda do |env, headers|
  env["rack.input"] = StringIO.new("")
  Main.restore_session(env, {})
  env["rack.session"]["user_id"] = 7
  seen = Hash.new { |h, k| h[k] = [] }
  tp = TracePoint.new(:c_call) { |t| seen[t.method_id] << t.self.dup if t.self.is_a?(String) }
  tp.enable { Main.commit_session(env, headers) }
  seen
end

headers = { "content-type" => "text/html", "x-frame-options" => "SAMEORIGIN", "set-cookie" => ["a=1; Path=/"] }
seen = commit.({}, headers)
lowered = seen[:downcase].select { |s| headers.key?(s) || s.empty? }
raise "committing the session lowered #{lowered.inspect}, want none" unless lowered.empty?
raise "committing the session split #{seen[:split].inspect}, want nothing" unless seen[:split].empty?
lines = headers["set-cookie"]
raise "the cookie lines are #{lines.inspect}" unless lines.size == 2 && lines[0] == "a=1; Path=/" && lines[1].start_with?("#{name}=")
raise "a plain request's session cookie is Secure" if lines[1].include?("; Secure")

# No cookie set yet, the blog's common case: still no name lowered, and the session's line is the header.
headers = { "content-type" => "text/html", "x-frame-options" => "SAMEORIGIN", "x-content-type-options" => "nosniff" }
seen = commit.({}, headers)
lowered = seen[:downcase].select { |s| headers.key?(s) || s.empty? }
raise "committing the session with no cookie set lowered #{lowered.inspect}, want none" unless lowered.empty?
raise "the only cookie line is #{headers["set-cookie"].inspect}" unless headers["set-cookie"].size == 1 && headers["set-cookie"][0].start_with?("#{name}=")

headers = { "content-type" => "text/html" }
commit.({ "HTTP_X_FORWARDED_PROTO" => " HTTPS , http" }, headers)
raise "behind an https proxy the session cookie is not Secure: #{headers.inspect}" unless headers["set-cookie"].last.end_with?("; Secure")
headers = { "content-type" => "text/html" }
commit.({ "HTTP_X_FORWARDED_PROTO" => "http, https" }, headers)
raise "the proxy's first scheme is http, the cookie is Secure" if headers["set-cookie"].last.include?("; Secure")
headers = { "content-type" => "text/html" }
commit.({ "HTTPS" => "on" }, headers)
raise "an https request's session cookie is not Secure" unless headers["set-cookie"].last.end_with?("; Secure")

headers = { "content-type" => "text/html", "Set-Cookie" => "b=2" }
commit.({}, headers)
raise "a Rack 2 Set-Cookie key did not get the line: #{headers.inspect}" unless headers["Set-Cookie"].size == 2 && !headers.key?("set-cookie")
headers = { "SET-COOKIE" => "c=3", "set-cookie" => ["d=4"] }
commit.({}, headers)
raise "the line went to #{headers.inspect}, want the first spelling" unless headers["SET-COOKIE"].size == 2 && headers["set-cookie"] == ["d=4"]
# A name that lowers to set-cookie without being it in ASCII (a Kelvin sign for the k) was found by lowering; it still is.
kelvin = "Set-CooKie"
headers = { kelvin => "e=5" }
commit.({}, headers)
raise "the line went to #{headers.inspect}, want #{kelvin.inspect}" unless headers[kelvin].size == 2 && headers.size == 1
puts "ok"
"##,
        )
        .assert_passes();
}

/// A new session's id is its 16 random bytes as 32 lowercase hex digits in
/// UTF-8, what Rails' `generate_sid` answers (`SecureRandom.hex(16)`, then
/// `encode!(Encoding::UTF_8)`), written by one `unpack1` instead of a
/// `format` and an append per byte: the blog's bench sends no cookie, so
/// every request it measures makes one.
#[test]
fn a_new_session_id_is_its_random_bytes_in_hex_written_at_once() {
    super::emit_and_run::real_blog()
        .run_ruby(
            r##"
sid = ActionDispatch::CookieStore.generate_sid
raise "the id #{sid.inspect} is not 32 lowercase hex digits" unless sid.match?(/\A[0-9a-f]{32}\z/)
raise "the id is #{sid.encoding}, Rails' generate_sid answers UTF-8" unless sid.encoding == Encoding::UTF_8
raise "the id is frozen" if sid.frozen?
(0..255).each_slice(16) do |slice|
  bytes = slice.pack("C*")
  MessageDigest.define_singleton_method(:secure_random_bytes) { |_n| bytes }
  want = slice.map { |b| format("%02x", b) }.join
  got = ActionDispatch::CookieStore.generate_sid
  raise "bytes #{slice.inspect} give #{got.inspect}, want #{want.inspect}" unless got == want
end
fixed = [0, 15, 240, 255].pack("C*") * 4
MessageDigest.define_singleton_method(:secure_random_bytes) { |_n| fixed }
20.times { ActionDispatch::CookieStore.generate_sid }
empty = GC.stat(:total_allocated_objects)
100.times { nil }
empty = GC.stat(:total_allocated_objects) - empty
before = GC.stat(:total_allocated_objects)
100.times { ActionDispatch::CookieStore.generate_sid }
per = (GC.stat(:total_allocated_objects) - before - empty) / 100.0
raise "a session id allocates #{per} objects, want at most 2 (the hex and the id)" if per > 2.2
puts "ok"
"##,
        )
        .assert_passes();
}

fn ruby_script() -> String {
    format!(
        r#"require "cgi"
# cable.rb requires nio4r and websocket-driver, the reactor's gems, which
# the unit job does not install; `Cable.identify` never reaches the
# reactor, so the features are marked loaded and left empty, as in
# tests/overlay_cable_identity.rb.
%w[nio websocket/driver].each {{ |feature| $LOADED_FEATURES << feature + ".rb" }}
module NIO; end
module WebSocket; end
require File.expand_path("cable", Dir.pwd)
Rails.secret_key_base = {secret:?}
RAILS_COOKIE = {rails:?}

def get(path, cookie)
  env = {{ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "",
          "HTTP_HOST" => "localhost", "rack.input" => StringIO.new("") }}
  env["HTTP_COOKIE"] = "{key}=" + cookie unless cookie.nil?
  Main.run_rack(env)
end

# The session cookie a response set, as the browser sends it back.
def session_cookie(headers)
  Array(headers["set-cookie"]).map {{ |line| line[/\A{key}=([^;]*)/, 1] }}.compact.first
end

def cable(cookie)
  env = {{ "PATH_INFO" => "/cable" }}
  env["HTTP_COOKIE"] = "{key}=" + cookie unless cookie.nil?
  Cable.identify(env).nil? ? "refused" : "accepted"
end

status, headers, _ = get("/sign-in", nil)
signed_in = session_cookie(headers)
puts "sign-in #{{status}} #{{signed_in ? "sets {key}" : "sets no session"}}"
puts "cable with the session: #{{cable(signed_in)}}"
puts "cable without a cookie: #{{cable(nil)}}"
tampered = (signed_in[0] == "A" ? "B" : "A") + signed_in[1..]
puts "cable with a tampered cookie: #{{cable(tampered)}}"
_, headers, body = get("/whoami", signed_in)
puts "whoami: #{{body.join}}"
shown = session_cookie(headers) || signed_in
_, _, body = get("/whoami", shown)
puts "whoami again: #{{body.join}}"
rails = CGI.escape(RAILS_COOKIE)
_, _, body = get("/whoami", rails)
puts "rails cookie whoami: #{{body.join}}"
puts "rails cookie cable: #{{cable(rails)}}"
print "RAW=" + CGI.unescape(signed_in) + "\n"
"#,
        secret = contract::SECRET,
        rails = contract::RAILS_COOKIE,
        key = contract::KEY,
    )
}
