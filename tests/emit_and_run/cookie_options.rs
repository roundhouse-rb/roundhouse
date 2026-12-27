//! The options of a cookie write and the cookies a request carries; the Spinel twin is `tests/spinel_toolchain/cookie_options.rs`.

use super::cookie_options_app::{WANT, app};

#[test]
fn a_cookie_goes_out_and_comes_back_as_rails_sends_and_reads_it() {
    let script = format!("{WANT}{}", r##"
def ask(path, query, cookie)
  Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query, "HTTP_HOST" => "www.example.com", "HTTP_COOKIE" => cookie, "rack.input" => StringIO.new(""))
end
WANT.each do |kind, cookie, want|
  got = seen(kind, Array(ask("/jars/write", "kind=#{kind}", cookie)[1]["set-cookie"]).select { |line| line.start_with?("k=") })
  raise "#{kind} with #{cookie.inspect}: #{got.inspect}, want #{want.inspect}" unless got == want
end
# The first of a repeated name; a name is not decoded, so `%5F%5FHost-s` is not the `__Host-s` a browser guards.
body = ask("/jars/read", "", "a=1; a=2; %5F%5FHost-s=evil; b=x%20y+z")[2].join
raise body unless body == "a=1|__Host-s=|b=x y z"
# A server that takes TLS itself says so in Rack's scheme alone.
_, headers, = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/jars/write", "QUERY_STRING" => "kind=secure", "HTTP_HOST" => "www.example.com", "rack.url_scheme" => "https", "rack.input" => StringIO.new(""))
raise headers.inspect unless headers["set-cookie"].to_a.any? { |line| line.start_with?("k=v;") && line.include?("Secure") }
# A gem above the controller writes while the request before this one is still the parked one.
other = ActionDispatch::Request.new({ "HTTP_HOST" => "www.other.test" }, {})
ActionController::Current.request = other
early = ActionDispatch::Request.new({ "HTTP_HOST" => "www.example.com" }, {})
early.cookie_jar[:k] = { value: "v", domain: :all }
raise early.cookie_jar.cookie_lines(false, "www.example.com").inspect unless early.cookie_jar.cookie_lines(false, "www.example.com") == ["k=v; Domain=example.com; Path=/; SameSite=Lax"]
puts "cookies passed"
"##);
    app().run_ruby(&script).assert_passes();
}
