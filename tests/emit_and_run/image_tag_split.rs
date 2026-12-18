//! `image_tag` with a src known only per call and literal options (Campfire's
//! sidebar avatars) is emitted as `image_tag_around(HEAD, src, TAIL)`: the tag
//! around the src is two constants built once by the runtime's own
//! `image_tag` (`hoist_constants::split_image_tag`). The emitted app renders
//! the tag `image_tag` renders, with `size:` expanded after the src and every
//! option's value escaped, for a src that happens to spell the runtime's cut
//! mark too: the mark only cuts the constant halves, never a src.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/views/articles/show.html.erb",
        "  <h1 class=\"font-bold text-4xl\"><%= @article.title %></h1>\n",
        concat!(
            "  <h1 class=\"font-bold text-4xl\"><%= @article.title %></h1>\n",
            "  <div id=\"avatar\"><%= image_tag \"/avatars/#{@article.id}.png\", size: \"16x24\", aria: { hidden: \"true\" }, alt: %q(Tom & \"Jerry\" <x>) %></div>\n",
            "  <div id=\"marked\"><%= image_tag \"/roundhouse-image-tag-src/#{@article.id}\", size: \"16x24\", aria: { hidden: \"true\" }, alt: %q(Tom & \"Jerry\" <x>) %></div>\n",
        ),
    )
}

const TEST: &str = r#"require "test_helper"

class ImageTagSplitControllerTest < ActionDispatch::IntegrationTest
  test "a per-call src is written between image_tag's own halves" do
    article = articles(:one)
    get article_url(article)
    assert_response :success
    assert_includes response.body, %(<div id="avatar"><img aria-hidden="true" alt="Tom &amp; &quot;Jerry&quot; &lt;x&gt;" src="/avatars/#{article.id}.png" width="16" height="24" /></div>)
    assert_includes response.body, %(<div id="marked"><img aria-hidden="true" alt="Tom &amp; &quot;Jerry&quot; &lt;x&gt;" src="/roundhouse-image-tag-src/#{article.id}" width="16" height="24" /></div>)
    view = File.read(File.expand_path("app/views/articles/show.rb", Dir.pwd))
    assert_equal 2, view.scan("ActionView::ViewHelpers.image_tag_around(").size, view
  end
end
"#;

#[test]
fn a_per_call_src_image_tag_renders_image_tags_tag() {
    app()
        .write("test/controllers/image_tag_split_controller_test.rb", TEST)
        .run_test("test/controllers/image_tag_split_controller_test.rb")
        .assert_passes();
}
