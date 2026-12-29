//! `route_params_app` on CRuby.

use super::route_params_app::{ANSWERS, SENT, SENT_ANSWER, app};

#[test]
fn params_hold_the_controller_and_the_action() {
    let paths: Vec<&str> = ANSWERS.iter().map(|(path, _)| *path).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
%w[{}].each do |path|
  at, query = path.split("?")
  _, _, body = Main.run_rack({{ "REQUEST_METHOD" => "GET", "PATH_INFO" => at, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") }})
  text = +""
  body.each {{ |part| text << part }}
  puts "#{{path}} #{{text}}"
end
sent = {SENT:?}
_, _, body = Main.run_rack({{ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/sent/7", "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "CONTENT_TYPE" => "multipart/form-data; boundary=b", "CONTENT_LENGTH" => sent.bytesize.to_s, "rack.input" => StringIO.new(sent) }})
text = +""
body.each {{ |part| text << part }}
puts "sent #{{text}}"
"##,
        paths.join(" ")
    ));
    run.assert_passes();
    for (path, body) in ANSWERS {
        let line = format!("{path} {body}\n");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
    assert!(run.stdout.contains(&format!("sent {SENT_ANSWER}\n")), "{}", run.stdout);
}
