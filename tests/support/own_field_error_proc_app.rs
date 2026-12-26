//! #1590: an app's own `ActionView::Base.field_error_proc` runs on the tag of each field with errors. The expected page is
//! Action View 8.1.4's own.

use super::emit_and_run;

/// The issue's own initializer.
pub const PROC: &str = r#"ActionView::Base.field_error_proc = Proc.new do |html_tag, _instance|
  if html_tag =~ /<(input|textarea|select)/
    html_tag = html_tag.sub(/<(input|textarea|select)/, '<\1 aria-invalid="true"')
  end
  html_tag.html_safe
end
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("config/initializers/field_error_proc.rb", PROC).write(
        "app/views/articles/_form.html.erb",
        r#"<%= form_with(model: article) do |form| %>
<%= form.label :title %>
<%= form.text_field :title, class: "a" %>
<%= form.text_area :body, rows: 4 %>
<%= form.check_box :title %>
<%= form.select :title, ["a", "b"] %>
<%= form.radio_button :title, "x" %>
<%= form.hidden_field :title %>
<%= form.submit "Save" %>
<% end %>
"#,
    )
}

pub const SCRIPT: &str = r##"wrong = Article.new(title: "", body: "")
wrong.valid?
page = Views::Articles.form(wrong)
[
  "\n<label for=\"article_title\">Title</label>\n",
  "\n<input aria-invalid=\"true\" class=\"a\" type=\"text\" value=\"\" name=\"article[title]\" id=\"article_title\" />\n",
  "\n<textarea aria-invalid=\"true\" rows=\"4\" name=\"article[body]\" id=\"article_body\">\n</textarea>\n",
  "\n<input name=\"article[title]\" type=\"hidden\" value=\"0\" /><input aria-invalid=\"true\" type=\"checkbox\" value=\"1\" name=\"article[title]\" id=\"article_title\" />\n",
  "\n<select aria-invalid=\"true\" name=\"article[title]\" id=\"article_title\">",
  "\n<input aria-invalid=\"true\" type=\"radio\" value=\"x\" name=\"article[title]\" id=\"article_title_x\" />\n",
  "\n<input type=\"hidden\" value=\"\" name=\"article[title]\" id=\"article_title\" />\n",
].each { |tag| raise "#{tag} in #{page}" unless page.include?(tag) }
raise page if page.include?("field_with_errors")
right = Views::Articles.form(Article.new(title: "t", body: "long enough <body>"))
raise right if right.include?("aria-invalid")
raise right unless right.include?("long enough &lt;body&gt;</textarea>")
puts "field_error_proc passed"
"##;
