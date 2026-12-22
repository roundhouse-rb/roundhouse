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

  def interval_minutes=(v)
    @interval_minutes = v.to_i
  end
end
"#,
        )
        .write(
            "app/models/custom_names_base.rb",
            r#"class CustomNamesBase
  include ActiveModel::Model
  include ActiveModel::Attributes

  attribute :a, :string

  def self.attribute_names
    [ "custom_class" ]
  end

  def attribute_names
    [ "custom_instance" ]
  end
end
"#,
        )
        .write(
            "app/models/custom_names_child.rb",
            r#"class CustomNamesChild < CustomNamesBase
  attribute :b, :string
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

  def mutated_buffer_body(article)
    s = "".html_safe
    s << article.title.to_s
    s
  end

  def icon_nav_badge(label, &icon)
    safe_join([capture(&icon), link_to(label, "/articles")])
  end

  def escaped_h_append(text)
    s = "".html_safe
    s << h(text)
    s
  end

  def mutated_capture_badge(extra, &icon)
    content = capture(&icon)
    content << extra.to_s
    content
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
<section class="mutated"><%= Timing.span { mutated_buffer_body(@article) } %></section>
<section class="escaped-h"><%= escaped_h_append(@article.title) %></section>
<section class="captured"><%= icon_nav_badge("Docs") do %><svg viewBox="0 0 24 24"></svg><% end %></section>
<section class="mutated-capture"><%= mutated_capture_badge(@article.title) do %><i>ok</i><% end %></section>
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
    assert_includes response.body, '<section class="mutated">&lt;b&gt;unsafe&lt;/b&gt;</section>'
    assert_includes response.body, '<section class="escaped-h">&lt;b&gt;unsafe&lt;/b&gt;</section>'
    assert_includes response.body, '<section class="captured"><svg viewBox="0 0 24 24"></svg><a href="/articles">Docs</a></section>'
    assert_includes response.body, '<section class="mutated-capture"><i>ok</i>&lt;b&gt;unsafe&lt;/b&gt;</section>'

    refute nil.html_safe?
    refute "plain".html_safe?
    assert "<b>ok</b>".html_safe.html_safe?
    assert 42.html_safe?

    buf = "<div>".html_safe
    buf << "<b>x</b>"
    buf.safe_concat("</div>")
    assert_equal "<div>&lt;b&gt;x&lt;/b&gt;</div>", buf
    assert buf.html_safe?

    mutated = "<b>x</b>".html_safe
    mutated.sub!("x", "<script>")
    refute mutated.html_safe?
    mutated_all = "<b>x</b>".html_safe
    mutated_all.gsub!("x", "<script>")
    refute mutated_all.html_safe?

    captured_sub = "abc123def456".html_safe
    captured_sub.sub!(/(\d+)/) { "[#{$1}|#{Regexp.last_match(1)}]" }
    assert_equal "abc[123|123]def456", captured_sub
    refute captured_sub.html_safe?

    captured_gsub = "abc123def456".html_safe
    captured_gsub.gsub!(/(\d+)/) { "[#{$1}|#{Regexp.last_match(1)}]" }
    assert_equal "abc[123|123]def[456|456]", captured_gsub
    refute captured_gsub.html_safe?

    translated = "abc".html_safe
    translated.tr!("a", "<")
    assert_equal "<bc", translated
    refute translated.html_safe?
  end

  test "ActiveModel::Attributes classes expose class and instance attribute_names" do
    assert_equal [ "title", "interval_minutes", "active" ], LoopForm.attribute_names
    assert_equal [ "title", "interval_minutes", "active" ], LoopForm.new.attribute_names
    assert_equal [ "code", "count" ], PlainAttrs.attribute_names
    assert_equal [ "code", "count" ], PlainAttrs.new.attribute_names
    assert_equal [ "id", "title", "body", "preview_label" ], Article.attribute_names
    assert_equal [ "custom_class" ], CustomNamesChild.attribute_names
    assert_equal [ "custom_instance" ], CustomNamesChild.new.attribute_names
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
