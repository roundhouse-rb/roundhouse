//! `config.paths["config/routes.rb"].concat(Dir[…])`: each appended file is
//! a `draw` of its own, loaded after config/routes.rb in `Dir[]`'s order, so
//! the first definition of a path wins. A `namespace :api, format: "json"`
//! makes every route inside answer json with no extension or Accept, and
//! refuses another extension, unless the route names its own format. The
//! expected answers are Rails 8.1.4's (`support/route_files/oracle.rb`).

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::route_files_contract::{EXPECTED, app};

#[test]
fn appended_route_files_and_a_scope_format_dispatch_as_rails_does() {
    let script = format!(
        r##"require "stringio"
require "json"
JSON.parse({EXPECTED:?}).each do |key, (status, body)|
  path, accept = key.split("|", 2)
  path, ext = path.split(".", 2)
  env = {{ "REQUEST_METHOD" => "GET", "PATH_INFO" => ext ? "#{{path}}.#{{ext}}" : path, "QUERY_STRING" => "" }}
  env["HTTP_ACCEPT"] = accept if accept
  got_status, got_body = Main.dispatch_core(env, StringIO.new(""))
  got_body = got_body.is_a?(Array) ? got_body.join : got_body.to_s
  raise "#{{key}}: #{{got_status}} #{{got_body[0, 200]}}" unless got_status == status && (status != 200 || got_body == body)
end
puts "route files passed"
"##
    );
    let run = app().run_ruby(&script);
    run.assert_passes();
    assert!(run.stdout.contains("route files passed"), "{}", run.stdout);
}

#[test]
fn rails_oracle_confirms_the_route_files_answers() {
    let output = std::process::Command::new("ruby")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/route_files/oracle.rb"))
        .output()
        .expect("Rails oracle");
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}
