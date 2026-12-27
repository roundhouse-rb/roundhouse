//! A route helper's query option given values its `String?` does not cover (#1652). Rails renders each with `to_param`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/pager_probe.rb",
            r#"class PagerProbe
  include Rails.application.routes.url_helpers

  def initialize(json)
    @json = json
  end

  def paths
    [articles_path(page: 1, per: "3"), articles_path(page: "2"), articles_path(page: @json["n"]), articles_path(page: nil), articles_path(sort: :title), articles_path(article_id: "x"),
     articles_path(tags: ["a"]), articles_path(tags: [@json["n"]]), articles_path(article_ids: [1])]
  end
end
"#,
        )
}

pub const SCRIPT: &str = r#"
require "base64"
got = PagerProbe.new({ "n" => 5 }).paths.join(" ")
want = "/articles?page=1&per=3 /articles?page=2 /articles?page=5 /articles /articles?sort=title /articles?article_id=x /articles?tags%5B%5D=a /articles?tags%5B%5D=5 /articles?article_ids%5B%5D=1"
raise got unless got == want
puts "query options passed"
"#;
