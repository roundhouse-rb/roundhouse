//! The options of a cookie write in the Spinel binary; the Ruby twin is `tests/emit_and_run/cookie_options.rs`.

use super::cookie_options_app::{WANT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_cookie_goes_out_as_rails_sends_it() {
    let script = format!("{WANT}{}", r##"
WANT.each do |kind, cookie, want|
  request = ActionDispatch::Request.new
  request.host = "www.example.com"
  ActionController::Current.request = request
  controller = JarsController.new
  controller.params = { "kind" => kind }
  controller.cookies = ActionController::CookieJar.new(ActionController::CookieJar.parse_header(cookie)).for_host("www.example.com")
  controller.process_action(:write)
  got = seen(kind, controller.cookies.cookie_lines(false, "www.example.com"))
  raise "#{kind} with #{cookie.inspect}: #{got.inspect}, want #{want.inspect}" unless got == want
end
puts "cookies passed"
"##);
    app().run_spinel(&script).assert_passes();
}
