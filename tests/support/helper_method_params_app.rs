//! `helper_method :params` in one controller, and what every view reads of the request. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/loans\", to: \"loans#index\"\n  get \"/desks\", to: \"desks#index\"\n  get \"/shelves\", to: \"shelves#index\"\n")
        .write("app/controllers/loans_controller.rb", LOANS)
        .write("app/controllers/desks_controller.rb", "class DesksController < ApplicationController\n  def index\n  end\nend\n")
        .write("app/views/loans/index.html.erb", PAGE)
        .write("app/views/desks/index.html.erb", "<p>desks <%= params[:from] %></p>\n")
        .write("app/models/shelf_list.rb", "class ShelfList\n  def params = [\"own\"]\nend\n")
        .write("app/controllers/shelves_controller.rb", SHELVES)
        .write("app/controllers/exports_controller.rb", "class ExportsController < LoansController\n  def index\n  end\n\n  def params = {}\nend\n")
        .write("app/views/shelves/index.html.erb", "<p>shelves <%= flash_text %> <%= params[:from] %></p>\n")
        .write(TEST, REQUESTS)
}

pub const TEST: &str = "test/controllers/loans_controller_test.rb";

const LOANS: &str = r##"class LoansController < ApplicationController
  helper_method :params, :session, :request, :response, :shelf

  def index
    session[:desk] = "d1"
  end

  def shelf = "s1"
end
"##;

const SHELVES: &str = r##"class ShelvesController < ApplicationController
  helper_method :flash_text, :params

  def index
  end

  def flash_text = ShelfList.new.params.first
end
"##;

const PAGE: &str = r##"<p><%= params[:from] %>|<%= params["from"] %>|<%= params.dig(:reader, :name) %>|<%= session[:desk] %>|<%= request.path %>|<%= shelf %>|<%= response.status %></p>
<%= form_with url: "/loans", method: :get do |form| %>
<%= form.date_field :from, value: params[:from].presence %>
<% end %>
"##;

const REQUESTS: &str = r##"require "test_helper"

class LoansControllerTest < ActionDispatch::IntegrationTest
  test "the view that declares it reads the request" do
    get "/loans?from=2026-03-04&reader[name]=ann"
    assert_includes response.body, "<p>2026-03-04|2026-03-04|ann|d1|/loans|s1|200</p>"
    assert_includes response.body, %(value="2026-03-04")
  end

  test "a plain class with a params of its own changes nothing" do
    get "/shelves?from=2026-03-04"
    assert_includes response.body, "<p>shelves own 2026-03-04</p>"
  end

  test "another controller's view does too" do
    get "/desks?from=2026-03-04"
    assert_includes response.body, "<p>desks 2026-03-04</p>"
  end
end
"##;
