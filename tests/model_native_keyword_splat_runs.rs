//! Model methods with native keyword parameters keep `**` keyword splats on
//! Ruby-family targets (`app.native_library_keywords`), matching library
//! classes. Without registering model methods in `native_keyword_methods`,
//! calls resolved to a model method (class methods, self-sends with
//! non-literal keyword defaults, and `Model.new.method(**h)` in test helpers)
//! fell back to legacy `**` erasure and raised `ArgumentError` in Ruby 3+.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ARTICLE_METHODS: &str = r##"class Article < ApplicationRecord
  def self.default_actor
    "system"
  end

  def self.record!(action:, actor: default_actor, **data)
    "#{action}:#{actor}:#{data[:tag]}:#{data[:via]}"
  end

  def self.record_with_extra(action, **data)
    record!(action: action, **data)
  end

  def hide_with(action, **actor)
    record_hiding(action, **actor)
  end

  def record_hiding(action, actor: Article.default_actor)
    "#{action}:#{actor}"
  end

  def apply!(by:, **fields)
    "#{by}:#{fields[:title]}:#{fields[:kind]}"
  end
"##;

const ARTICLE_TEST: &str = r##"require "test_helper"

class ArticleTest < ActiveSupport::TestCase
  test "model class and instance keyword splats work" do
    record = ->(action, **data) { Article.record!(action: action, tag: "t1", **data) }
    assert_equal "created:system:t1:api", record.call("created", via: "api")
    assert_equal "ana:News:note", build_applied(kind: "note")
    assert_equal "bia:Custom:note", build_applied(by: "bia", title: "Custom", kind: "note")
  end

  private
    def build_applied(by = "ana", **fields)
      Article.new.apply!(by: by, title: "News", **fields)
    end
end
"##;

#[test]
fn model_native_keyword_methods_keep_splats_on_ruby_target() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_METHODS,
        )
        .write("test/models/article_test.rb", ARTICLE_TEST)
        .run_ruby(
            r##"
got = Article.record_with_extra("moved", tag: "ops", via: "web")
raise "class self-send: #{got.inspect}" unless got == "moved:system:ops:web"

extra = { actor: "ana", via: "mcp" }
got = Article.record!(action: "archived", tag: "eng", **extra)
raise "class const send: #{got.inspect}" unless got == "archived:ana:eng:mcp"

a = Article.new
got = a.hide_with("hidden", actor: "bia")
raise "instance non-literal default with key: #{got.inspect}" unless got == "hidden:bia"
got = a.hide_with("unhidden")
raise "instance non-literal default omitted: #{got.inspect}" unless got == "unhidden:system"

fields = { title: "Draft", kind: "post" }
got = Article.new.apply!(by: "ana", **fields)
raise "constructed instance apply!: #{got.inspect}" unless got == "ana:Draft:post"

puts "model native kwsplat ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "model native kwsplat ok\n");

    let emitted_test =
        std::fs::read_to_string(run.emitted.join("test/models/article_test.rb")).unwrap();
    assert!(
        emitted_test.contains("Article.record!(**"),
        "expected Article.record! in test body to keep ** splat:\n{emitted_test}"
    );
    assert!(
        emitted_test.contains("Article.new.apply!(**"),
        "expected Article.new.apply! in test helper to keep ** splat:\n{emitted_test}"
    );
}
