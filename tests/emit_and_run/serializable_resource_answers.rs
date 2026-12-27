//! `SerializableResource`'s `to_json`, `serializable_hash`, `root:`, a
//! resource kept in a local or read in a view, and
//! `ActiveModelSerializers.config.adapter`, against what
//! active_model_serializers 0.10.16 answers.

use super::emit_and_run;
use super::serializable_resource_answers_app as answers;

const RENDERS: &str = r#"class CardsController < ApplicationController
  def show
    render json: Article.first, serializer: PlainSerializer
  end
end
"#;

#[test]
fn a_serializable_resource_answers_as_the_gem_does() {
    let run = answers::overlay().run_ruby(&format!("{}{}", answers::CHECK, answers::ASSERTIONS));
    run.assert_passes();
    assert!(run.stdout.contains("resource answers OK"), "stdout:\n{}\nstderr:\n{}", run.stdout, run.stderr);
}

#[test]
fn a_configured_json_adapter_roots_a_resource() {
    let run = answers::configured("ActiveModelSerializers.config.adapter = :json\n")
        .run_ruby(&format!("{}{}", answers::CHECK, answers::CONFIGURED_ASSERTIONS));
    run.assert_passes();
    assert!(run.stdout.contains("configured adapter OK"), "stdout:\n{}\nstderr:\n{}", run.stdout, run.stderr);
}

#[test]
fn a_configured_json_adapter_roots_a_render() {
    answers::configured("ActiveModel::Serializer.config.adapter = :json\n")
        .write("app/controllers/cards_controller.rb", RENDERS)
        .edit("config/routes.rb", "  resources :articles do", "  get \"card\" => \"cards#show\"\n  resources :articles do")
        .write(
            "test/controllers/cards_controller_test.rb",
            r#"require "test_helper"

class CardsControllerTest < ActionDispatch::IntegrationTest
  test "the root" do
    get "/card"
    article = Article.first
    assert_equal({ "article" => { "id" => article.id, "title" => article.title } }, JSON.parse(response.body))
  end
end
"#,
        )
        .run_test("test/controllers/cards_controller_test.rb")
        .assert_passes();
}

/// A view's text is a template, not Ruby the source walk reads: the use there emitted a call on the gem's class.
#[test]
fn a_view_reads_a_resource() {
    answers::overlay()
        .edit(
            "app/views/articles/show.html.erb",
            "<hr class=\"my-8\">",
            "<hr class=\"my-8\">\n<script id=\"card\"><%= raw ActiveModelSerializers::SerializableResource.new(@article, serializer: PlainSerializer).to_json %></script>",
        )
        .edit(
            "test/controllers/articles_controller_test.rb",
            "  test \"should get index\" do",
            r##"  test "a serializer's text in a view" do
    get article_url(@article)
    assert_includes response.body, "<script id=\"card\">{\"id\":#{@article.id},\"title\":\"#{@article.title}\"}</script>"
  end

  test "should get index" do"##,
        )
        .run_test("test/controllers/articles_controller_test.rb")
        .assert_passes();
}

/// Not every text: where no typed writer stands only the runtime encoder answers, which the strict targets lack.
#[test]
fn a_resources_text_is_written_or_an_error_off_the_ruby_family() {
    const SERIALIZER: &str = "class CardSerializer < ActiveModel::Serializer\n  attributes :id, :title\nend\n";
    const NESTED: &str = "class CardSerializer < ActiveModel::Serializer\n  attributes :id\n  attribute(:nested) { { at: object.created_at } }\nend\n";
    let app = |serializer: &str| {
        emit_and_run::real_blog().write("app/serializers/card_serializer.rb", serializer).edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord",
            "class Article < ApplicationRecord\n  def card_text\n    ActiveModelSerializers::SerializableResource.new(self, serializer: CardSerializer).to_json\n  end\n",
        )
    };
    for target in [roundhouse::project::BuildTarget::Python, roundhouse::project::BuildTarget::Rust, roundhouse::project::BuildTarget::Go] {
        let (_, errors) = app(SERIALIZER).emit(target);
        assert!(errors.is_empty(), "{target:?}: {errors:#?}");
        let (_, errors) = app(NESTED).emit(target);
        assert!(!errors.is_empty(), "{target:?} emits a text it can't write");
    }
}
