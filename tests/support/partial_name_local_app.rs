//! A partial that renders another whose name its caller hands it. Expected values: Rails 8.1.4.

use super::emit_and_run::{Overlay, real_blog};

pub fn app() -> Overlay {
    let mut app = real_blog()
        .write("app/views/shared/_box.html.erb", "[<% if local_assigns[:top] %><%= render top %><% end %><%= title %>]")
        .write("app/views/shared/_bare.html.erb", "[<%= render top %>]")
        .write("app/views/shared/_plain.html.erb", "<%# locals: (title:, top: \"desk/side\") -%>[<%= render top %><%= title %>]")
        .write("app/views/desk/_head.html.erb", "<b>head</b>")
        .write("app/views/desk/_side.html.erb", "<i>side</i>");
    for (name, page) in PAGES {
        app = app.write(&format!("app/views/articles/_{name}.html.erb"), page);
    }
    app
}

const PAGES: &[(&str, &str)] = &[
    ("given", r##"<%= render "shared/box", top: "desk/head", title: article.title %>"##),
    ("keyed", r##"<%= render partial: "shared/box", locals: { top: "desk/side", title: "k" } %>"##),
    ("chosen", r##"<%= render "shared/box", top: article.title == "a" ? "desk/head" : nil, title: "c" %>"##),
    ("without", r##"<%= render "shared/box", title: "w" %>"##),
    ("bare", r##"<%= render "shared/bare", top: article.title == "a" ? "desk/side" : nil %>"##),
    ("declared", r##"<%= render "shared/plain", title: "d" %><%= render "shared/plain", title: "e", top: "desk/head" %>"##),
];

pub const SCRIPT: &str = r##"def page
  io = +""
  yield io
  io.gsub(/\s*\n\s*/, "")
rescue ArgumentError => e
  "raised"
end
a = Article.new(title: "a", body: "x")
b = Article.new(title: "b", body: "x")
got = [a, b].flat_map do |article|
  [
    page { |io| Views::Articles.given_into(io, article, nil, nil) },
    page { |io| Views::Articles.keyed_into(io, article, nil, nil) },
    page { |io| Views::Articles.chosen_into(io, article, nil, nil) },
    page { |io| Views::Articles.without_into(io, article, nil, nil) },
    page { |io| Views::Articles.bare_into(io, article, nil, nil) },
    page { |io| Views::Articles.declared_into(io, article, nil, nil) }
  ]
end
want = [
  "[<b>head</b>a]", "[<i>side</i>k]", "[<b>head</b>c]", "[w]", "[<i>side</i>]", "[<i>side</i>d][<b>head</b>e]",
  "[<b>head</b>b]", "[<i>side</i>k]", "[c]", "[w]", "raised", "[<i>side</i>d][<b>head</b>e]"
]
raise got.inspect unless got == want
puts "partial name passed"
"##;
