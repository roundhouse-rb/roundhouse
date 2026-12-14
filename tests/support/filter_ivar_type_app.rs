//! An ivar a before_action sets and then guards with an early `return` keeps its type in the action: the filter stays
//! a preamble call (a `return` would leave the action if it were spliced in), and the action's association query
//! (`@x.comments.where(…)`) still becomes the association's relation. lobsters' `/~:user/standing` read its
//! `@showing_user.comments.where(…)` off an Array and answered 500. Shared by `emit_and_run::filter_ivar_type` and
//! the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/standings_controller_test.rb";

const CONTROLLER: &str = "class StandingsController < ApplicationController\n  before_action :load_article\n\n  def show\n    n = @shown.comments.where(commenter: \"bea\").count\n    render plain: \"#{@shown.title} #{n}\"\n  end\n\n  private\n\n  def load_article\n    @shown = if request.user_agent == \"enumerator\"\n      if rand(0..100) == 23\n        Article.new(title: \"x\")\n      end\n    else\n      Article.find_by(id: params[:id])\n    end\n\n    if @shown.nil?\n      head :not_found\n      return false\n    end\n  end\nend\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        // A second owner of `comments`, as lobsters' User and Story both are: the name alone no longer says whose.
        .edit("db/schema.rb", "  create_table \"comments\", force: :cascade do |t|\n", "  create_table \"shelves\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  create_table \"comments\", force: :cascade do |t|\n    t.integer \"shelf_id\"\n")
        .write("app/models/shelf.rb", "class Shelf < ApplicationRecord\n  has_many :comments\nend\n")
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/standings/:id\", to: \"standings#show\"\n")
        .write("app/controllers/standings_controller.rb", CONTROLLER)
        .write(
            TEST,
            r#"require "test_helper"

class StandingsControllerTest < ActionDispatch::IntegrationTest
  test "a filter's guarded ivar keeps its association query" do
    a = Article.create!(title: "Standing", body: "Body long enough.")
    a.comments.create!(commenter: "bea", body: "one")
    a.comments.create!(commenter: "bea", body: "two")
    a.comments.create!(commenter: "cal", body: "three")
    get "/standings/#{a.id}"
    assert_response :success
    assert_equal "Standing 2", response.body
    get "/standings/0"
    assert_response :not_found
  end
end
"#,
        )
}
