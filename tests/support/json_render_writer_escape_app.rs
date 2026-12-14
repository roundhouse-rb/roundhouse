//! `render json: <record>` written through the record's `as_json_str` escapes `<>&` as the response's policy says, as
//! Rails' renderer does: not at all under `load_defaults 8.1` (real-blog's), and `<` etc. where the controller sets
//! `escape_json_responses = true`. A title holding the six characters `<` stays that text either way.
//! Shared by `emit_and_run::json_render_writer_escape` (ruby) and the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/controllers/article_payloads_controller_test.rb";

fn base(controller_head: &str, expected: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/article_payloads/:id\", to: \"article_payloads#show\"\n")
        .write(
            "app/controllers/article_payloads_controller.rb",
            &format!("{controller_head}  def show\n    render json: Article.find(params[:id])\n  end\nend\n"),
        )
        .write(
            TEST,
            &format!(
                r#"require "test_helper"

class ArticlePayloadsControllerTest < ActionDispatch::IntegrationTest
  test "a record's JSON escapes as the response says" do
    a = Article.create!(title: "<b>&" + "\\u003c", body: "Body long enough for validation.")
    get "/article_payloads/#{{a.id}}"
    assert_response :success
    assert_includes response.body, %("title":"{expected}")
  end
end
"#
            ),
        )
}

pub fn app() -> emit_and_run::Overlay {
    base("class ArticlePayloadsController < ApplicationController\n", r"<b>&\\\\u003c")
}

pub fn app_escaped() -> emit_and_run::Overlay {
    base(
        "class ArticlePayloadsController < ApplicationController\n  self.escape_json_responses = true\n\n",
        r"\\u003cb\\u003e\\u0026\\\\u003c",
    )
}
