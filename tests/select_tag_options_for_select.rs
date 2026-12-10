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
  end
end
"#,
        )
        .write(
            "app/views/widgets/index.html.erb",
            r#"<%= select_tag "check_degree", options_for_select([ [ "Editor & <Admin>", "editor" ], [ "Reader", "reader" ] ], @selected), id: "db-scope-check-degree" %>
"#,
        )
        .run_ruby(
            r#"
require_relative "app/controllers/widgets_controller"

controller = WidgetsController.new
controller.params = { "degree" => "reader" }
controller.index
html = controller.response_body.strip
want = '<select name="check_degree" id="db-scope-check-degree"><option value="editor">Editor &amp; &lt;Admin&gt;</option>' + "\n" + '<option selected="selected" value="reader">Reader</option></select>'
raise "unexpected html:\n#{html}\nwant:\n#{want}" unless html == want
puts "select_tag ok"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "select_tag ok\n");
}
