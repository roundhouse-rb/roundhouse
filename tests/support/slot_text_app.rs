//! What `content_for` and `provide` put into a slot is escaped as `<%= %>` escapes it, once, wherever the slot is read. A
//! user's `@article.title` was markup in the layout's `<title>`, and `provide` put nothing there.
//! The expected page is Action View 8.1.4's.

use super::emit_and_run;

const VIEW: &str = r##"<% content_for :title, @article.title %><% provide :kind, "a <b>" %><%= content_for :shown, @article.title %>
<% content_for :mixed, @article.title %><% content_for :mixed, raw("<hr>") %><% content_for(:mixed) { "<" } %>
<% content_for :link, link_to("a&b", "/x?a&b") %><% content_for :back, "/a?b=1&c=2" %>
<% content_for :block do %><i title="q"><%= @article.title %></i><% end %>
[1]<%= yield :kind %>
[2]<%= content_for(:shown) %>
[3]<%= yield :mixed %>
[4]<%= content_for(:link) || "none" %>
[5]<%= content_for(:none) || "a <b>" %>
[6]<%= content_for(:title).presence || "none" %>
[7]<%= link_to "x", content_for(:back) || "/" %>
[8]<%= tag.meta content: content_for(:title) %>
[9]<%= tag.meta content: content_for(:none) %>
[10]<%= content_for(:block) %>
[11]<%= (content_for(:none) || @article.title).presence %>
[12]<%= tag.meta content: (content_for(:none) || @article.title).presence %>
[13]<%= content_for(:none) || (@article.title if @article.body == "none") || nil || "Fallback" %>
[14]<%= tag.meta content: content_for(:none) || content_for(:title) %>
[15]<% content_for :"og-title" do %>a<% content_for :"og-title", @article.title %>b<% end %><%= yield :"og-title" %>
"##;

const LAYOUT: &str = r##"<title><%= content_for(:title) || "Site" %></title><meta name="t" content="<%= yield :title %>"><%= yield %>"##;

pub const SCRIPT: &str = r##"page = Views::Layouts.application(Views::Articles.show(Article.new(title: "</title><script>&", body: "b")))
t = "&lt;/title&gt;&lt;script&gt;&amp;"
want = {
  "1" => "a &lt;b&gt;", "2" => t, "3" => "#{t}<hr>&lt;", "4" => "<a href=\"/x?a&amp;b\">a&amp;b</a>", "5" => "a &lt;b&gt;", "6" => t,
  "7" => "<a href=\"/a?b=1&amp;c=2\">x</a>", "8" => "<meta content=\"#{t}\">", "9" => "<meta>", "10" => "<i title=\"q\">#{t}</i>",
  "11" => t, "12" => "<meta content=\"#{t}\">", "13" => "Fallback", "14" => "<meta content=\"#{t}\">", "15" => "#{t}ab",
}
want.each { |n, value| raise "#{n}: want #{value} in #{page}" unless page.include?("[#{n}]#{value}\n") }
raise page unless page.start_with?("<title>#{t}</title><meta name=\"t\" content=\"#{t}\">")
puts "slots passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/views/articles/show.html.erb", VIEW)
        .write("app/views/layouts/application.html.erb", LAYOUT)
}
