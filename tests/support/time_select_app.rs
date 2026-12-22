//! `form.time_select` on a time column. The expected markup is Rails 8.1.4's (`support/time_select/*.html`): a
//! record's 07:30 with no options, and a nil value with `default: { hour: "18", minute: "00" }` and an html `class:`,
//! whose hidden date fields are the day it renders. Shared by `emit_and_run::time_select` (ruby) and the Spinel lane.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n")
        .write(
            "app/views/articles/_form.html.erb",
            "<%= form_with(model: article) do |form| %><% if article.starts_at.nil? %><%= form.time_select :starts_at, { default: { hour: \"18\", minute: \"00\" } }, { class: \"form-control\" } %><% else %><%= form.time_select :starts_at %><% end %><% end %>\n",
        )
}

pub fn script() -> String {
    format!(
        r##"VALUE = {value:?}
DEFAULT_SELECTS = {selects:?}
def select_html(io)
  from = io.index("<input type=\"hidden\" id=\"article_starts_at_1i\"")
  to = io.rindex("</select>\n")
  raise "no time_select in:\n#{{io}}" if from.nil? || to.nil?
  io[from, to + "</select>\n".length - from]
end
a = Article.create!(title: "Timed", body: "A body long enough for validation.")
a.update!(starts_at: "2000-01-01 07:30:00")
io = +""
Views::Articles.form_into(io, Article.find(a.id), nil, nil)
got = select_html(io)
raise "value markup:\n#{{got}}" unless got == VALUE
before = Time.now.utc
io = +""
Views::Articles.form_into(io, Article.new, nil, nil)
got = select_html(io)
after = Time.now.utc
hidden_for = ->(today) {{ "<input type=\"hidden\" id=\"article_starts_at_1i\" name=\"article[starts_at(1i)]\" value=\"#{{today.year}}\" autocomplete=\"off\" />\n" \
  "<input type=\"hidden\" id=\"article_starts_at_2i\" name=\"article[starts_at(2i)]\" value=\"#{{today.month}}\" autocomplete=\"off\" />\n" \
  "<input type=\"hidden\" id=\"article_starts_at_3i\" name=\"article[starts_at(3i)]\" value=\"#{{today.day}}\" autocomplete=\"off\" />\n" }}
# The render's own day, which a UTC midnight between the reads may leave on either side.
raise "default markup:\n#{{got}}" unless [before, after].any? {{ |t| got == hidden_for.(t) + DEFAULT_SELECTS }}
puts "time_select passed"
"##,
        value = include_str!("time_select/rails_value.html"),
        selects = include_str!("time_select/rails_default_selects.html"),
    )
}
