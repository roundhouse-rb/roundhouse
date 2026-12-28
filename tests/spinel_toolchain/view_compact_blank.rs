//! `compact_blank` in a template: Spinel cannot add the method to `Array` or `Hash`, so the call raised `NoMethodError`.
//! The expected values are Rails 8.1's own.

use super::emit_and_run;

const PAGE: &str = r#"<title><%= ["Site", content_for(:title)].compact_blank.join(" | ") %></title>
<p><%= [@entry.name, " ", "", "<b>"].compact_blank.join(",") %></p>
<nav><%= safe_join([link_to("Home", "/"), nil, "<i>"].compact_blank, " ") %></nav>
<ul><%= safe_join([false, @entry.name && "<li>", @entry.name.nil? && link_to("New", "/new"), *["<b>", ""], "Last"].compact_blank, "-") %></ul>
<a data-keys="<%= { name: @entry.name, kind: "x" }.compact_blank.keys.join(",") %>"></a>
"#;

const SCRIPT: &str = r#"def expect(html, wanted)
  wanted.each { |w| raise "missing #{w}: #{html}" unless html.include?(w) }
end
nav = "<nav><a href=\"/\">Home</a> &lt;i&gt;</nav>"
expect(Views::Pages.show(Entry.new), ["<title>Site</title>", "<p>&lt;b&gt;</p>", nav, "<ul><a href=\"/new\">New</a>-&lt;b&gt;-Last</ul>", "data-keys=\"kind\""])
ActionView::ViewHelpers.content_for_set(:title, "Home")
expect(Views::Pages.show(Entry.new(name: "Ada")), ["<title>Site | Home</title>", "<p>Ada,&lt;b&gt;</p>", nav, "<ul>&lt;li&gt;-&lt;b&gt;-Last</ul>", "data-keys=\"name,kind\""])
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"entries\" do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/entry.rb", "class Entry < ActiveRecord::Base\nend\n")
        .write("app/controllers/pages_controller.rb", "class PagesController < ActionController::Base\n  def show\n    @entry = Entry.new\n  end\nend\n")
        .write("app/views/pages/show.html.erb", PAGE)
}

#[test]
fn a_template_drops_blank_values() {
    app().run_ruby(SCRIPT).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_template_drops_blank_values_on_spinel() {
    app().run_spinel(SCRIPT).assert_passes();
}
