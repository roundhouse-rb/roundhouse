//! CRuby `.html_safe` preservation across value boundaries and
//! `ActiveModel::Attributes` `.attribute_names`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

#[test]
fn cruby_preserves_html_safe_and_synthesizes_attribute_names() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :articles do |t|
    t.string :title
    t.text :body
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/articles/:id", to: "articles#show"
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/article.rb",
            r#"class Article < ApplicationRecord
  attribute :preview_label, :string
end
"#,
        )
        .write(
            "app/models/loop_form.rb",
            r#"class LoopForm
  include ActiveModel::Model
  include ActiveModel::Attributes

  attribute :title, :string
  attribute :interval_minutes, :integer
  attribute :active, :boolean
end
"#,
        )
        .write(
            "app/models/plain_attrs.rb",
            r#"class PlainAttrs
  include ActiveModel::Attributes

  attribute :code, :string
  attribute :count, :integer
end
"#,
        )
        .write(
            "app/models/timing.rb",
            r#"class Timing
  def self.span
    yield
  end
end
"#,
        )
        .write(
            "app/helpers/application_helper.rb",
            r##"module ApplicationHelper
  def wrap_if_safe(html)
    return html unless html.html_safe?
    "<div class=\"wrapped\">#{html}</div>".html_safe
  end

  def rich_body(article)
    wrap_if_safe(article.body.to_s.html_safe)
  end

  def unsafe_body(article)
    wrap_if_safe(article.title.to_s)
  end
end
"##,
        )
        .write(
            "app/controllers/articles_controller.rb",
            r#"class ArticlesController < ApplicationController
  def show
    @article = Article.find(params[:id])
  end
end
"#,
        )
        .write(
            "app/views/articles/show.html.erb",
            r#"<section class="rich"><%= Timing.span { rich_body(@article) } %></section>
<section class="unsafe"><%= Timing.span { unsafe_body(@article) } %></section>
"#,
        )
        .write(
            "test/controllers/articles_controller_test.rb",
            r#"require "test_helper"

class ArticlesControllerTest < ActionDispatch::IntegrationTest
  test "CRuby preserves html_safe across helper and wrapper block boundaries" do
    article = Article.create!(title: "<b>unsafe</b>", body: "<p>hello</p>")
    get "/articles/#{article.id}"
    assert_response :success
    assert_includes response.body, '<section class="rich"><div class="wrapped"><p>hello</p></div></section>'
    assert_includes response.body, '<section class="unsafe">&lt;b&gt;unsafe&lt;/b&gt;</section>'

    refute nil.html_safe?
    refute "plain".html_safe?
    assert "<b>ok</b>".html_safe.html_safe?
    assert 42.html_safe?
  end

  test "ActiveModel::Attributes classes expose class and instance attribute_names" do
    assert_equal [ "title", "interval_minutes", "active" ], LoopForm.attribute_names
    assert_equal [ "title", "interval_minutes", "active" ], LoopForm.new.attribute_names
    assert_equal [ "code", "count" ], PlainAttrs.attribute_names
    assert_equal [ "code", "count" ], PlainAttrs.new.attribute_names
    assert_equal [ "id", "title", "body", "preview_label" ], Article.attribute_names
  end
end
"#,
        )
        .run_test("test/controllers/articles_controller_test.rb");

    run.assert_passes();
}

#[test]
fn spinel_still_erases_html_safe_in_helpers() {
    let (emitted, _errors) = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "app/models/badge_formatter.rb",
            "class BadgeFormatter\n  def self.badge(text)\n    \"<span>#{text}</span>\".html_safe\n  end\nend\n",
        )
        .emit(BuildTarget::Spinel);

    let formatter = std::fs::read_to_string(emitted.as_path().join("app/models/badge_formatter.rb"))
        .expect("read badge_formatter.rb");
    assert!(
        !formatter.contains(".html_safe"),
        "Spinel AOT must still erase .html_safe:\n{formatter}"
    );
}
