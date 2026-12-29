//! `layout_by_action_app` on CRuby.

use super::layout_by_action_app::{ANSWERS, app};

#[test]
fn a_layout_method_is_read_for_each_action() {
    let paths: Vec<&str> = ANSWERS.iter().map(|(path, _)| *path).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
%w[{}].each do |path|
  _, _, body = Main.run_rack({{ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") }})
  text = +""
  body.each {{ |part| text << part }}
  puts [path, text].inspect
end
"##,
        paths.join(" ")
    ));
    run.assert_passes();
    for (path, body) in ANSWERS {
        let line = format!("[{path:?}, {body:?}]\n");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}

#[test]
fn a_layout_method_that_asks_the_request_is_still_reported() {
    let (_tree, errors) = app()
        .edit("app/controllers/signs_controller.rb", "    return nil if action_name == \"plain\"\n", "    return \"admin\" if request.headers[\"X-Admin\"]\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("determine_layout")), "{errors:?}");
}
