//! `select_tag` and `options_for_select` render unescaped `<select>` and
//! `<option>` markup in emitted ERB views via `ActionView::ViewHelpers`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONFIG: &str = "Rails.application.configure do\n  config.eager_load = false\nend\n";

#[test]
fn select_tag_with_options_for_select_renders_unescaped_in_erb_view() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/widgets\", to: \"widgets#index\"\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  def index
    @selected = params[:degree]
    @untrusted = params[:untrusted]
  end
end
"#,
        )
        .write(
            "app/views/widgets/index.html.erb",
            r#"<%= select_tag "check_degree", options_for_select([ [ "Editor & <Admin>", "editor" ], [ "Reader", "reader" ] ], @selected), id: "db-scope-check-degree" %>
<%= options_for_select(@untrusted) %>
<%= select_tag "raw_input", @untrusted %>
<%= options_for_select(raw("<option value=\"ok\">OK</option>")) %>
<%= select_tag "nested_str", options_for_select("<b>") %>
"#,
        )
        .run_ruby(
            r#"
require_relative "app/controllers/widgets_controller"

controller = WidgetsController.new
controller.params = { "degree" => "reader", "untrusted" => "</select><script>alert(1)</script>" }
controller.index
lines = controller.response_body.strip.split("\n")
want_select = '<select name="check_degree" id="db-scope-check-degree"><option value="editor">Editor &amp; &lt;Admin&gt;</option>' + "\n" + '<option selected="selected" value="reader">Reader</option></select>'
actual_select = lines[0..1].join("\n")
raise "unexpected select html:\n#{actual_select}\nwant:\n#{want_select}" unless actual_select == want_select
raise "options_for_select did not escape untrusted string: #{lines[2]}" unless lines[2] == "&lt;/select&gt;&lt;script&gt;alert(1)&lt;/script&gt;"
raise "select_tag did not escape untrusted string: #{lines[3]}" unless lines[3] == '<select name="raw_input" id="raw_input">&lt;/select&gt;&lt;script&gt;alert(1)&lt;/script&gt;</select>'
raise "options_for_select did not preserve raw SafeString: #{lines[4]}" unless lines[4] == '<option value="ok">OK</option>'
raise "select_tag double-escaped options_for_select string: #{lines[5]}" unless lines[5] == '<select name="nested_str" id="nested_str">&lt;b&gt;</select>'

# CRuby overlay SafeString returned by options_for_select is frozen against unescaped << mutation.
opts = ActionView::ViewHelpers.options_for_select([["A", "a"]])
mutated = false
begin
  opts << "</select><script>alert(1)</script>"
  mutated = true
rescue FrozenError
end
raise "options_for_select overlay result must be frozen against <<" if mutated
raise "frozen overlay options must still render unescaped" unless ActionView::ViewHelpers.select_tag("x", opts) == '<select name="x" id="x"><option value="a">A</option></select>'
raise "last multiple: false override must not append [] to name" unless ActionView::ViewHelpers.select_tag("tags", nil, { :multiple => true, "multiple" => false }) == '<select name="tags" id="tags"></select>'
raise "two-arg last multiple: false override must not append [] to name" unless ActionView::ViewHelpers.select_tag("tags", { :multiple => true, "multiple" => false }) == '<select name="tags" id="tags"></select>'
puts "select_tag ok"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "select_tag ok\n");
}
