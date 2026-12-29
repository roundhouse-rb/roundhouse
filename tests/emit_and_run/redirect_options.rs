//! `redirect_options_app` on CRuby.

use super::redirect_options_app::{ANSWERS, app};

#[test]
fn a_redirect_goes_where_rails_sends_it() {
    let paths: Vec<&str> = ANSWERS.iter().map(|(path, ..)| *path).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
%w[{}].each do |path|
  status, headers, _ = Main.run_rack({{ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") }})
  puts "#{{path}} #{{status.to_i}} #{{headers["location"] || headers["Location"]}}"
end
"##,
        paths.join(" ")
    ));
    run.assert_passes();
    for (path, status, location) in ANSWERS {
        let line = format!("{path} {status} {location}\n");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}
