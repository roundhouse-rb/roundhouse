//! A layout's `controller_name` / `action_name`, shared by `emit_and_run::layout_controller_name` (ruby) and
//! `spinel_toolchain::layout_controller_name` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/layout_names_controller_test.rb";

/// A layout's `controller_name` / `action_name` are the rendering action's, as Rails' view reads them off the
/// controller (lobsters' layout links a story page's short URL only `if controller_name == "stories" &&
/// action_name == "show"`).
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/views/layouts/application.html.erb",
            "<head>\n",
            "<head>\n    <meta name=\"where\" content=\"<%= controller_name %>#<%= action_name %>\">\n    <% if controller_name == \"articles\" && action_name == \"index\" %><link rel=\"marker\" href=\"/m\"><% end %>\n",
        )
        .write(
            "test/controllers/layout_names_controller_test.rb",
            r#"require "test_helper"

class LayoutNamesControllerTest < ActionDispatch::IntegrationTest
  test "the layout knows the action" do
    get articles_url
    assert_includes response.body, %(<meta name="where" content="articles#index">)
    assert_includes response.body, %(<link rel="marker" href="/m">)
    get article_url(articles(:one))
    assert_includes response.body, %(<meta name="where" content="articles#show">)
    assert_not_includes response.body, %(<link rel="marker")
  end
end
"#,
        )
}
