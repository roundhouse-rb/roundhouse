//! A link's `method:` and `remote:` are `data-` attributes, `form_tag` sends the verb it is given, and a button with no text
//! has Rails' own. `method="delete"` on a link was an attribute no browser reads, so the link was a GET, and a `form_tag`
//! was a POST whatever its `method:`. The expected page is Action View 8.1.4's.

use super::emit_and_run;

const HELPER: &str = r##"module ArticlesHelper
  def remove_link(article)
    link_to "Remove", "/articles/#{article.title}", method: :delete, class: "r"
  end
end
"##;

const VIEW: &str = r##"[1]<%= link_to "x", "/a", method: :delete %>
[2]<%= link_to "x", "/a", method: "post", rel: "me", class: "c" %>
[16]<%= link_to "x", "/a", "method" => "delete", rel: nil %><%= form_tag("/x", "method" => "put") do %>in<% end %><%= button_tag nil %>
[17]<% verb = @article.body == "b" ? :get : :put %><%= form_tag("/x", method: verb) do %>in<% end %><%= form_tag("/x", method: nil) do %>on<% end %>
[18]<% verb = :delete %><%= link_to "x", "/a", method: verb, "data-method" => "put", title: (verb = :get).to_s %><%= link_to "y", "/a", method: false %>
[3]<%= link_to "x", "/a", method: :get %>
[4]<%= link_to "x", "/a", remote: true, data: { a: 1 } %>
[5]<%= link_to "/a", method: :put do %><b>x</b><% end %>
[6]<%= link_to_if true, "x", "/a", method: :delete, rel: "nofollow" %>
[7]<%= remove_link(@article) %>
[8]<%= form_tag("/x", method: :delete, class: "c") do %>in<% end %>
[9]<%= form_tag("/x", method: :get) do %>in<% end %>
[10]<%= form_tag("/x") do %>in<% end %>
[11]<%= button_tag %><%= button_tag "Go", type: "button" %>
[12]<%= form_with(model: @article) do |f| %><%= f.button %><% end %>
[13]<%= text_area_tag "a", "b", size: "10x5" %>
[15]<% if @article.persisted? %><%= button_to "Go", @article %><%= button_to "Go", @article, method: :delete %><% end %>
[14]<%= link_to "x", "/a", method: (@article.body == "b" ? :patch : :post) %>
"##;

pub const SCRIPT: &str = r##"page = Views::Articles.show(Article.new(title: "t", body: "b")).gsub(/<input type="hidden" name="authenticity_token"[^>]*>/, "").gsub(" autocomplete=\"off\"", "")
want = {
  "1" => ["data-method=\"delete\"", "rel=\"nofollow\""], "2" => ["data-method=\"post\"", "rel=\"me nofollow\"", "class=\"c\""],
  "16" => ["data-method=\"delete\"", "rel=\"nofollow\"", "name=\"_method\" value=\"put\"", ">Button</button>"],
  "17" => [" method=\"get\">in</form>", " method=\"post\">on</form>"], "18" => ["data-method=\"delete\"", "title=\"get\"", "<a href=\"/a\">y</a>"],
  "3" => ["data-method=\"get\""], "4" => ["data-remote=\"true\"", "data-a=\"1\""], "5" => ["data-method=\"put\"", "><b>x</b></a>"],
  "6" => ["data-method=\"delete\"", "rel=\"nofollow\""], "7" => ["data-method=\"delete\"", "href=\"/articles/t\"", "class=\"r\""],
  "8" => ["class=\"c\"", " method=\"post\"", "name=\"_method\" value=\"delete\"", "in</form>"], "9" => [" method=\"get\"", ">in</form>"],
  "10" => [" method=\"post\"", ">in</form>"], "11" => [">Button</button>", ">Go</button>"], "12" => [">Create Article</button>"],
  "13" => ["cols=\"10\"", "rows=\"5\"", ">\nb</textarea>"], "14" => ["data-method=\"patch\"", "rel=\"nofollow\""],
}
lines = page.split(/^\[(\d+)\]/).drop(1).each_slice(2).to_h
want.each { |n, parts| parts.each { |part| raise "#{n}: no #{part} in #{lines[n]}" unless lines[n].include?(part) } }
saved = Views::Articles.show(Article.create!(title: "Saved one", body: "Long enough a body"))[/^\[15\].*/]
raise saved unless saved.scan(/name="_method" value="(\w+)"/).flatten == ["patch", "delete"]
raise lines["3"] if lines["3"].include?("rel=")
raise lines["18"] if lines["18"].include?("put")
raise lines["9"] if lines["9"].include?("_method")
raise page if page.include?(" remote=") || page.include?("size=") || page.include?("<a method=")
puts "methods passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/helpers/articles_helper.rb", HELPER).write("app/views/articles/show.html.erb", VIEW)
}
