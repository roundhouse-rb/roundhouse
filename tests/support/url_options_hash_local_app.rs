//! A `_url` helper handed an options Hash local, in a class with its own `default_url_options` (lobsters' `Routes`
//! includes the url helpers in `class << self`): the URL takes the class's host and protocol and keeps the `anchor:`,
//! after the query. `Routes.comment_target_url` rendered the request's host with no `#c_…`, so the comment JSON's
//! `url` differed from Rails'. The call's own options are read in the order it wrote them. Shared by `emit_and_run::url_options_hash_local` (ruby) and the Spinel lane.

use super::emit_and_run;

pub const TEST: &str = "test/models/article_links_test.rb";

const LINKS: &str = "class ArticleLinks\n  class << self\n    include Rails.application.routes.url_helpers\n\n    def default_url_options\n      { host: \"example.test\", protocol: \"https\" }\n    end\n\n    def anchored_url(article, extra = false)\n      options = { anchor: \"c_#{article.id}\" }\n      options[:ref] = \"x\" if extra\n      article_url(article, options)\n    end\n\n    def ordered_url(article)\n      options = { protocol: \"http\" }\n      article_url(article, protocol: options[:protocol], port: bump(options))\n    end\n\n    def bump(options)\n      options[:protocol] = \"ftp\"\n      8080\n    end\n  end\nend\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/models/article_links.rb", LINKS)
        .write(
            TEST,
            r#"require "test_helper"

class ArticleLinksTest < ActiveSupport::TestCase
  test "an options Hash local keeps the anchor and the class's host" do
    a = Article.create!(title: "Links", body: "Body long enough.")
    assert_equal "https://example.test/articles/#{a.id}#c_#{a.id}", ArticleLinks.anchored_url(a)
    assert_equal "https://example.test/articles/#{a.id}?ref=x#c_#{a.id}", ArticleLinks.anchored_url(a, true)
    assert_equal "http://example.test:8080/articles/#{a.id}", ArticleLinks.ordered_url(a)
  end
end
"#,
        )
}
