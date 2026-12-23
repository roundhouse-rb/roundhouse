use super::emit_and_run;
use roundhouse::project::BuildTarget;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/views/articles/show.html.erb", "  <%= render @article.comments %>\n", "  <%= render @article.comments %>\n  <%= render \"comments/bell\", article: @article %>\n")
        .write(
            "app/views/comments/_bell.html.erb",
            r##"<%= turbo_frame_tag dom_id(article, :notes), src: article_path(article), data: { turbo_frame_url_param: article_comments_path(article) } do %>
  <p><%= article.title %></p>
<% end %>
"##,
        )
}

/// The options of a frame written out in the page hold URLs as a link does: campfire's bell asks for
/// `/rooms/1/involvement`. The partial is another model's, as there: a later pass knows a record of its own model.
/// CRuby's helpers take the record itself, so only the emitted call shows it.
#[test]
fn a_frames_options_pass_a_records_id_to_a_route_helper() {
    let run = app().run_ruby(
        r##"
article = Article.create!(title: "First", body: "A body long enough.")
html = Views::Comments.bell(nil, nil, nil, article)
raise html unless html.include?(%(src="/articles/#{article.id}")) && html.include?(%(data-turbo-frame-url-param="/articles/#{article.id}/comments"))
puts "frame ok"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("frame ok"), "{}", run.stdout);
    let (tree, errors) = app().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let view = std::fs::read_to_string(tree.join("app/views/comments/_bell.rb")).expect("the partial");
    for call in ["RouteHelpers.article_path(article.id)", "RouteHelpers.article_comments_path(article.id)"] {
        assert!(view.contains(call), "{call}\n{view}");
    }
}
