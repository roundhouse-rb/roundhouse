//! lobsters' `CabinetHelper#as_user` sets `@user` around a bare `yield`; the template's
//! `<% as_user nil do %>…<% end %>` blocks were dropped, so `/cabinet` rendered none of them.
//! Shared by `emit_and_run::ivar_yield_helper` (ruby) and `spinel_toolchain::ivar_yield_helper` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/viewers_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/viewers\", to: \"viewers#index\"\n")
        .write("app/controllers/viewers_controller.rb", "class ViewersController < ApplicationController\n  def index\n    @viewer = \"Ann\"\n  end\nend\n")
        .write(
            "app/helpers/viewers_helper.rb",
            "module ViewersHelper\n  def as_viewer name\n    @viewer = name\n    yield\n    @viewer = nil\n  end\nend\n",
        )
        .write("app/views/viewers/_greeting.html.erb", "<p><%= @viewer || \"visitor\" %></p>\n")
        .write(
            "app/views/viewers/index.html.erb",
            "<%= render \"viewers/greeting\" %>\n<% as_viewer \"Bob\" do %>\n<%= render \"viewers/greeting\" %>\n<% end %>\n<% as_viewer nil do %>\n<%= render \"viewers/greeting\" %>\n<% end %>\n<i><%= @viewer || \"none\" %></i>\n",
        )
        .write(
            TEST,
            r#"require "test_helper"

class ViewersControllerTest < ActionDispatch::IntegrationTest
  test "a helper that sets an ivar around yield is seen by the block" do
    get "/viewers"
    assert_response :success
    assert_equal ["Ann", "Bob", "visitor"], response.body.scan(%r{<p>(.*?)</p>}).flatten
    assert_includes response.body, "<i>none</i>"
  end
end
"#,
        )
}
