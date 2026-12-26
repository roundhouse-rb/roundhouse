//! A model's own `as_json` with an array read from a NOT NULL column (`tags: comments.map(&:commenter)`, lobsters'
//! `Story`), whose reader answers nil before it is assigned: written as Rails writes it, `null` for a nil.
//! Shared by `emit_and_run::json_nullable_strings` (ruby) and the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/article_payloads_controller_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/article_payloads\", to: \"article_payloads#index\"\n  get \"/article_payloads/draft\", to: \"article_payloads#draft\"\n",
        )
        .edit("db/schema.rb", "    t.string \"commenter\"\n", "    t.string \"commenter\", null: false\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            r##"class Article < ApplicationRecord
  def as_json(options = {})
    keys = [
      :title,
      {names: comments.map(&:commenter)}
    ]
    json = {}
    keys.each do |k|
      if k.is_a?(Symbol)
        json[k] = send(k)
      elsif k.is_a?(Hash)
        json[k.keys.first] = if k.values.first.is_a?(Symbol)
          send(k.values.first)
        else
          k.values.first
        end
      end
    end
    json
  end

"##,
        )
        .write(
            "app/controllers/article_payloads_controller.rb",
            r##"class ArticlePayloadsController < ApplicationController
  def index
    respond_to do |format|
      format.json { render json: Article.where(body: "Body of the listed articles.").order(:id) }
    end
  end

  def draft
    article = Article.new(title: "Draft")
    article.comments.build(commenter: "Ann")
    article.comments.build
    render json: article
  end
end
"##,
        )
        .write(
            TEST,
            r##"require "test_helper"

class ArticlePayloadsControllerTest < ActionDispatch::IntegrationTest
  test "the names of each record" do
    a = Article.create!(title: "First", body: "Body of the listed articles.")
    a.comments.create!(commenter: "Zoe \"Z\"", body: "one")
    a.comments.create!(commenter: "Ann", body: "two")
    Article.create!(title: "Second", body: "Body of the listed articles.")
    get "/article_payloads", as: :json
    assert_equal %([{"title":"First","names":["Zoe \\"Z\\"","Ann"]},{"title":"Second","names":[]}]), response.body
  end

  test "a name not assigned yet is null" do
    get "/article_payloads/draft"
    assert_equal %({"title":"Draft","names":["Ann",null]}), response.body
  end
end
"##,
        )
}
