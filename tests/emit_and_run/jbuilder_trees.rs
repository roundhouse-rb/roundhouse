//! `jbuilder_trees_app` on CRuby.

use super::jbuilder_trees_app::{TEMPLATES, app};

#[test]
fn a_template_is_the_json_jbuilder_builds() {
    let names: Vec<&str> = TEMPLATES.iter().map(|(name, ..)| *name).collect();
    let run = app().run_ruby(&format!(
        r##"
require "stringio"
%w[{}].each do |name|
  status, _, body = Main.run_rack({{ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/#{{name}}", "QUERY_STRING" => "", "HTTP_HOST" => "x", "REMOTE_ADDR" => "1.1.1.1", "rack.input" => StringIO.new("") }})
  text = +""
  body.each {{ |part| text << part }}
  puts "#{{name}} #{{status.to_i}} #{{text}}"
end
"##,
        names.join(" ")
    ));
    run.assert_passes();
    for (name, _, body) in TEMPLATES {
        let line = format!("{name} 200 {body}\n");
        assert!(run.stdout.contains(&line), "{line}\n{}", run.stdout);
    }
}

#[test]
fn an_option_that_changes_what_an_array_of_partials_renders_is_reported() {
    let (tree, _) = app()
        .write("app/views/trees/added.json.jbuilder", "json.array! @comments, partial: \"comment\", as: :comment, layout: \"box\"\n")
        .write("app/views/trees/camel.json.jbuilder", "json.key_format! :upcase\njson.partial! \"comment\", comment: @comments.first\n")
        .write("app/views/trees/nested.json.jbuilder", "nested = Jbuilder.new { |j| j.name \"Jim\" }\njson.nested nested\n")
        .write("app/views/trees/shared_list.json.jbuilder", "json.partial! partial: \"comment\", as: :comment, loud: @comments.shift.content, collection: @comments.dup\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    for name in ["added", "camel", "nested", "shared_list"] {
        let view = std::fs::read_to_string(tree.join(format!("app/views/trees/{name}_json.rb"))).expect("the view");
        assert!(view.contains("not supported"), "{view}");
    }
}
