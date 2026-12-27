//! `permit` with a list the controller keeps in a constant or works out, and `fetch` of a key not sent, as Rails 8.1.4
//! answers: `TEST` passes unchanged in the same app under Rails.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/posts_controller_test.rb";

const FILES: &[(&str, &str)] = &[
    (
        "app/controllers/posting_controller.rb",
        r##"class PostingController < ApplicationController
  SHARED = %i[title].freeze
end
"##,
    ),
    (
        "app/controllers/posts_controller.rb",
        r##"class PostsController < PostingController
  ALLOWED = %i[title body].freeze
  WITH_LIST = [:title, { tags: [] }].freeze
  rescue_from ActionController::ParameterMissing do |e|
    render plain: "missing #{e.param}", status: :bad_request
  end

  def create
    article = Article.new(article_params)
    article.save!
    render plain: "#{article.title}: #{article.body}"
  end

  def listed
    article = params.require(:article).permit(WITH_LIST)
    render plain: "#{article[:title]}: #{article[:tags].join("+")}"
  end

  def shared
    render json: params.require(:article).permit(SHARED).to_h
  end

  def splatted
    render json: params.require(:article).permit(*ALLOWED, :extra).to_h
  end

  def fetched
    render plain: "[#{params.fetch(:token)}]"
  end

  private

  def article_params
    params.require(:article).permit(ALLOWED)
  end
end
"##,
    ),
    (
        TEST,
        r##"require "test_helper"

class PostsControllerTest < ActionDispatch::IntegrationTest
  SENT = { article: { title: "A title", body: "A body long enough", extra: "x", admin: "1", tags: ["p", "q"] } }

  test "a list in a constant" do
    post "/posts/create", params: SENT
    assert_response :success
    assert_equal "A title: A body long enough", response.body
    post "/posts/listed", params: SENT
    assert_equal "A title: p+q", response.body
    post "/posts/shared", params: SENT
    assert_equal({ "title" => "A title" }, JSON.parse(response.body))
    post "/posts/splatted", params: SENT
    assert_equal({ "title" => "A title", "body" => "A body long enough", "extra" => "x" }, JSON.parse(response.body))
  end

  test "what is not sent" do
    post "/posts/create"
    assert_response :bad_request
    assert_equal "missing article", response.body
    get "/posts/fetched"
    assert_response :bad_request
    assert_equal "missing token", response.body
    get "/posts/fetched", params: { token: "" }
    assert_equal "[]", response.body
  end
end
"##,
    ),
];

pub fn app() -> emit_and_run::Overlay {
    let app = emit_and_run::real_blog().edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  post \"/posts/create\", to: \"posts#create\"\n  post \"/posts/listed\", to: \"posts#listed\"\n  post \"/posts/shared\", to: \"posts#shared\"\n  post \"/posts/splatted\", to: \"posts#splatted\"\n  get \"/posts/fetched\", to: \"posts#fetched\"\n",
    );
    FILES.iter().fold(app, |app, (path, text)| app.write(path, text))
}
