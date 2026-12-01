//! A singleton url-helpers class's own `default_url_options`, shared by `emit_and_run::singleton_url_options` (ruby)
//! and `spinel_toolchain::singleton_url_options` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/controllers/singleton_urls_controller_test.rb";

/// A class that includes the route helpers in its singleton and defines `default_url_options` there (lobsters'
/// `Routes`, whose `user_url` names the configured domain) builds its `_url`s from those options, not from the request.
pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/link_routes.rb",
            "class LinkRoutes\n  class << self\n    include Rails.application.routes.url_helpers\n\n    def default_url_options\n      {host: \"blog.example\", protocol: \"https\"}\n    end\n  end\nend\n",
        )
        .edit(
            "app/views/articles/index.html.erb",
            "<%= turbo_stream_from \"articles\" %>\n",
            "<%= turbo_stream_from \"articles\" %>\n<p id=\"abs\"><%= LinkRoutes.article_url(@articles.first) %></p>\n",
        )
        .write(
            "test/controllers/singleton_urls_controller_test.rb",
            r#"require "test_helper"

class SingletonUrlsControllerTest < ActionDispatch::IntegrationTest
  test "the singleton's options name the host" do
    get articles_url
    assert_response :success
    assert_match %r{<p id="abs">https://blog\.example/articles/\d+</p>}, response.body
  end
end
"#,
        )
}
