//! The app `nested_record_form`'s Ruby lane (emit_and_run) and Spinel lane (spinel_toolchain) both run.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/views/comments/_form.html.erb",
            "<%= form_with model: [article, comment], class: \"nested-record\" do |form| %>\n  <%= form.text_field :body %>\n<% end %>\n",
        )
        .write(
            "app/views/comments/_url_form.html.erb",
            "<%= form_with model: [article, comment], url: article_path(article), class: \"nested-url\" do |form| %>\n  <%= form.text_field :body %>\n<% end %>\n",
        )
        .write(
            "app/views/comments/_ordered_form.html.erb",
            "<%= form_with url: article_path(article), data: { turbo: \"false\" }, class: \"ordered\", id: \"ordered-form\", html: { title: \"t\" } do |form| %>\n  <%= form.file_field :upload %>\n<% end %>\n",
        )
        .write(
            "app/views/comments/_override_form.html.erb",
            "<%= form_with url: article_path(article), html: { action: \"/other\", enctype: \"text/plain\" }, class: \"over\" do |form| %>\n  <%= form.file_field :upload %>\n<% end %>\n",
        )
        .edit(
            "app/views/articles/show.html.erb",
            "<h3 class=\"text-lg font-semibold mb-2\">Add a Comment</h3>\n",
            "<h3 class=\"text-lg font-semibold mb-2\">Add a Comment</h3>\n\n<%= render \"comments/form\", article: @article, comment: Comment.new(article: @article) %>\n<%= render \"comments/form\", article: @article, comment: @article.comments.first %>\n<%= render \"comments/url_form\", article: @article, comment: @article.comments.first %>\n<%= render \"comments/ordered_form\", article: @article %>\n<%= render \"comments/override_form\", article: @article %>\n",
        )
}

