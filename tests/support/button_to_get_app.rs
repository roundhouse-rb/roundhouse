//! `button_to …, method: :get` renders Rails' GET form: `method="get"`, with neither a method override nor the
//! authenticity token. lobsters' signup page wrote a POST form whose button answered with the token instead.
//! Shared by `emit_and_run::button_to_get` (ruby) and `spinel_toolchain::button_to_get` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/skip_buttons_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/skip_buttons\", to: \"skip_buttons#index\"\n")
        .write("app/controllers/skip_buttons_controller.rb", "class SkipButtonsController < ApplicationController\n  def index\n  end\nend\n")
        .write(
            "app/views/skip_buttons/index.html.erb",
            "<%= button_to \"Skip\", \"/\", :method => :get %>\n<%= button_to \"Drop\", \"/articles/1\", method: :delete %>\n",
        )
        .write(
            TEST,
            r#"require "test_helper"

class SkipButtonsControllerTest < ActionDispatch::IntegrationTest
  test "a GET button_to is a GET form without the token" do
    get "/skip_buttons"
    assert_response :success
    assert_includes response.body, %(<form action="/" method="get" class="button_to"><button type="submit">Skip</button></form>)
    assert_includes response.body, %(<form action="/articles/1" method="post" class="button_to"><input type="hidden" name="_method" value="delete")
  end
end
"#,
        )
}
