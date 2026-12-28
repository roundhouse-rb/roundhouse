//! `public_error_pages_app` on CRuby.

use super::public_error_pages_app::{ANSWERS, FORGED, app};

#[test]
fn an_error_is_answered_with_the_apps_own_page() {
    let asked: String = ANSWERS.iter().map(|(path, accept, ..)| format!("[\"GET\", {path:?}, {accept:?}], ")).collect();
    let forged: String = FORGED.iter().map(|(accept, ..)| format!("[\"POST\", \"/forged\", {accept:?}], ")).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
[{asked}{forged}].each do |verb, path, accept|
  env = {{ "REQUEST_METHOD" => verb, "PATH_INFO" => path.split("?")[0], "QUERY_STRING" => path.split("?")[1].to_s, "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") }}
  env["HTTP_ACCEPT"] = accept unless accept.empty?
  status, headers, body = Main.run_rack(env)
  text = +""
  body.each {{ |part| text << part }}
  puts [path, accept, status.to_i, headers.to_h.transform_keys(&:downcase)["content-type"], text].inspect
end
"##
    ));
    run.assert_passes();
    for (path, accept, status, kind, body) in ANSWERS {
        let line = format!("[{path:?}, {accept:?}, {status}, {kind:?}, {body:?}]");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
    for (accept, kind, body) in FORGED {
        // The controller answers this one itself, and spells its charset `utf-8`.
        let line = format!("[\"/forged\", {accept:?}, 422, {:?}, {body:?}]", kind.to_lowercase());
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}
