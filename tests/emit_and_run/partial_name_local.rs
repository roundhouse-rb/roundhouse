use super::partial_name_local_app::{SCRIPT, app};

#[test]
fn a_partial_named_by_its_caller_is_rendered() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("partial name passed"), "{}", run.stdout);
}

/// One caller whose name is not written out, or that may render the partial by another way, leaves the render as it was.
#[test]
fn a_name_that_is_not_written_out_stays_reported() {
    let index = "<% @articles.each do |article| %><%= render \"keyed\", article: article %><% end %>";
    let page = |call: &str| app().write("app/views/articles/_keyed.html.erb", call).write("app/views/articles/index.html.erb", index);
    let handler = "class ArticlesController < ApplicationController\n  rescue_from(ArgumentError) { render partial: \"shared/box\", locals: { top: params[:top], title: \"r\" } }\n";
    for case in [
        page("<%= render \"shared/box\", top: \"desk/#{article.title}\", title: \"k\" %>"),
        page("<%= render partial: \"shared/box\", object: article.title, as: :top, locals: { title: \"k\" } %>"),
        page("<%= render partial: \"shared/box\", locals: { \"top\" => \"desk/side\", title: \"k\" } %>"),
        page("<%= render \"box\", top: article.title, title: \"k\" %>"),
        app().edit("app/controllers/articles_controller.rb", "class ArticlesController < ApplicationController\n", handler),
    ] {
        let (_emitted, errors) = case.emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("render of an object")), "{errors:?}");
    }
}
