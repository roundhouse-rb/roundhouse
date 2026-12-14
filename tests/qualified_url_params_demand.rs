//! A `params:` passed to a url helper called on a class with its own `default_url_options`
//! (`ArticleLinks.article_url(7, host: …, params: {q: "x"})`) is rendered through `RouteHelpers.query_suffix`, which is
//! generated only where a call needs it. The demand check read receiverless calls alone, so an app whose only such
//! call is qualified rendered a helper that was never generated.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn a_qualified_url_call_with_params_renders_its_query() {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/models/article_links.rb",
            "class ArticleLinks\n  class << self\n    include Rails.application.routes.url_helpers\n\n    def default_url_options\n      { host: \"example.test\", protocol: \"https\" }\n    end\n  end\nend\n",
        )
        .write(
            "app/controllers/feeds_controller.rb",
            "class FeedsController < ApplicationController\n  def show\n    render plain: ArticleLinks.article_url(7, host: \"example.test\", params: { q: \"x\" })\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :articles, only: [:show]\n  get \"feed\", to: \"feeds#show\"\nend\n",
        )
        .run_ruby(
            r##"
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/feed", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
body.each { |part| text << part }
raise "#{status} #{text.inspect}" unless status == 200 && text == "https://example.test/articles/7?q=x"
puts "ALL OK"
"##,
        )
        .assert_passes();
}
