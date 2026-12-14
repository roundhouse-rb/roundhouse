//! A model's `as_json` that calls `super(only: [...])` with the list written in place, then adds a key, answers
//! `render json:` with that object: Rails keeps the listed names that are attributes, in the list's order, and drops
//! the rest. lobsters' `Tag#as_json` is this shape (with a misspelled `permit_by_new_user`), and `/tags.json` served
//! the HTML page instead. A column the row's `select` left out is not listed; an `attribute` declaration is. Shared by `emit_and_run::as_json_only_list` (ruby) and `spinel_toolchain::as_json_only_list`.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/article_feeds_controller_test.rb";

const CONTROLLER: &str = "class ArticleFeedsController < ApplicationController\n  def index\n    @articles = params[:narrow] ? Article.select(:id, :body).order(:id).to_a : Article.order(:id).to_a\n    respond_to do |format|\n      format.html { render plain: \"html\" }\n      format.json { render json: @articles }\n    end\n  end\nend\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n\n  attribute :nickname, :string, default: \"nick\"\n\n  def as_json\n    h = super(only: [:title, :not_a_column, :nickname, :id])\n    h[:shout] = body[0, 4].upcase\n    h\n  end\n",
        )
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/article_feeds\", to: \"article_feeds#index\"\n")
        .write("app/controllers/article_feeds_controller.rb", CONTROLLER)
        .write(
            TEST,
            r#"require "test_helper"

class ArticleFeedsControllerTest < ActionDispatch::IntegrationTest
  test "an as_json listing its only: names in place renders that object" do
    Comment.delete_all
    Article.delete_all
    a = Article.create!(title: "Feeds", body: "Body long enough.")
    get "/article_feeds.json"
    assert_response :success
    assert_equal %([{"title":"Feeds","nickname":"nick","id":#{a.id},"shout":"BODY"}]), response.body
    get "/article_feeds.json?narrow=1"
    assert_response :success
    assert_equal %([{"nickname":"nick","id":#{a.id},"shout":"BODY"}]), response.body
  end
end
"#,
        )
}
