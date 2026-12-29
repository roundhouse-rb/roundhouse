//! `<% note = capture do %>…<% end %>` in a view: the local holds markup, shown as it is. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    real_blog()
        .write("app/views/articles/_shown.html.erb", "<% note = capture do %><b><%= article.title %></b><% end %>[<%= note %>][<%= note %>]")
        .write("app/views/articles/_unused.html.erb", "<% note = capture do %>x<% end %><i><%= article.title %></i>")
        .write("app/views/articles/_mixed.html.erb", "<% note = article.title %><% note = capture do %><i>n</i><% end if article.body == \"never\" %>[<%= note %>]")
        .write("app/views/articles/_chosen.html.erb", "<% note = capture do %><% if article.title == \"<a>\" %>yes<% else %>no<% end %><% end %><p><%= note %></p>")
}

pub const SCRIPT: &str = r##"article = Article.new(title: "<a>", body: "x")
def page
  io = +""
  yield io
  io
end
got = [
  page { |io| Views::Articles.shown_into(io, article, nil, nil) },
  page { |io| Views::Articles.unused_into(io, article, nil, nil) },
  page { |io| Views::Articles.mixed_into(io, article, nil, nil) },
  page { |io| Views::Articles.chosen_into(io, article, nil, nil) }
]
want = ["[<b>&lt;a&gt;</b>][<b>&lt;a&gt;</b>]", "<i>&lt;a&gt;</i>", "[&lt;a&gt;]", "<p>yes</p>"]
raise got.inspect unless got == want
puts "captured local passed"
"##;
