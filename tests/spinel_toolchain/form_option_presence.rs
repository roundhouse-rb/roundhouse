//! `presence` / `present?` / `blank?` on a nil column in a field's options, on the binary (#2971).

use super::emit_and_run;

const FORM: &str = r#"<%= form_with model: @entry, url: "/" do |form| %>
<%= form.text_field :url, value: (@entry.url.presence || "unknown"), placeholder: @entry.url.presence %>
<%= form.hidden_field :url, value: (@entry.url.present? ? "yes" : "no"), id: "flag" %>
<%= form.email_field :url, id: "mail", disabled: @entry.url.blank? %>
<% end %>
<%= link_to "Read", "/read", title: @entry.url.presence || "untitled" %>
<%= submit_tag @entry.url.presence || "Send" %>"#;

const SCRIPT: &str = r#"def expect(html, wanted, unwanted)
  wanted.each { |w| raise "missing #{w}: #{html}" unless html.include?(w) }
  unwanted.each { |u| raise "unexpected #{u}: #{html}" if html.include?(u) }
end
expect(Views::Pages.form(Entry.new), ["value=\"unknown\"", "value=\"no\"", "disabled=\"disabled\"", "title=\"untitled\"", "value=\"Send\""], ["placeholder="])
expect(Views::Pages.form(Entry.new(url: "/a")), ["placeholder=\"/a\"", "value=\"yes\"", "title=\"/a\""], ["disabled=\"", "unknown"])
puts "option presence passed"
"#;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_nil_column_in_a_field_option_falls_back_on_spinel() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"entries\" do |t|\n    t.string \"url\"\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/entry.rb", "class Entry < ActiveRecord::Base\nend\n")
        .write("app/controllers/pages_controller.rb", "class PagesController < ActionController::Base\n  def form\n    @entry = Entry.new\n  end\nend\n")
        .write("app/views/pages/form.html.erb", FORM)
        .run_spinel(SCRIPT)
        .assert_passes();
}
