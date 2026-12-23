//! `f.file_field :image, direct_upload: true` renders the
//! `data-direct-upload-url` attribute activestorage.js looks for, not a
//! `direct_upload="true"` attribute. Rails' `file_field` consumes the
//! option (`convert_direct_upload_option_to_url`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn file_field_direct_upload_renders_the_upload_url() {
    let routes = r#"
Rails.application.routes.draw do
  post "events", to: "events#create", as: :events
  get  "events/edit", to: "events#edit"
end
"#;
    let controller = r#"
class EventsController < ApplicationController
  def edit
    @direct = params[:direct] == "1"
  end

  def create
    head :ok
  end
end
"#;
    let view = r#"
<%= form_with url: events_path do |f| %>
  <%= f.file_field :image, direct_upload: true, data: { controller: "up" } %>
  <%= f.file_field :plain, direct_upload: false %>
  <%= f.file_field :unset, direct_upload: nil %>
  <%= f.file_field :text_key, "direct_upload" => true %>
  <%= f.file_field :dynamic, direct_upload: @direct %>
<% end %>
"#;
    emit_and_run::empty_app()
        .write("config/routes.rb", routes)
        .write("app/controllers/events_controller.rb", controller)
        .write("app/views/events/edit.html.erb", view)
        .run_ruby(
            r#"
url = 'data-direct-upload-url="http://localhost/rails/active_storage/direct_uploads"'

[true, false].each do |direct|
  html = Views::Events.edit(direct)
  inputs = html.scan(/<input[^>]*type="file"[^>]*>/)
  raise "expected 5 file inputs: #{html}" unless inputs.length == 5
  image, plain, unset, text_key, dynamic = inputs

  raise "direct_upload leaked as an attribute: #{image}#{plain}#{unset}#{dynamic}" if (image + plain + unset + dynamic).include?("direct_upload=")
  raise "missing upload URL: #{image}" unless image.include?(url) && image.include?('data-controller="up"')
  raise "URL for direct_upload: false: #{plain}" if plain.include?("data-direct-upload-url")
  raise "URL for direct_upload: nil: #{unset}" if unset.include?("data-direct-upload-url")
  # Rails deletes only the Symbol key; a String one stays an attribute.
  raise "String key: #{text_key}" unless text_key.include?('direct_upload="true"') && !text_key.include?(url)
  raise "dynamic direct_upload (#{direct}): #{dynamic}" unless dynamic.include?(direct ? url : "<input")
  raise "URL for a false flag: #{dynamic}" if !direct && dynamic.include?("data-direct-upload-url")
end
"#,
        )
        .assert_passes();
}

/// The flag is read where the caller wrote it, once, and the caller's own
/// URL is still evaluated when the generated one replaces it. A String
/// `"direct_upload"` beside the Symbol one stays an attribute.
#[test]
fn file_field_direct_upload_keeps_the_options_evaluation() {
    let routes = r#"
Rails.application.routes.draw do
  post "events", to: "events#create", as: :events
  get  "events/edit", to: "events#edit"
end
"#;
    let controller = r#"
class EventsController < ApplicationController
  def edit
    @flags = [true, false]
    @urls = ["/first", "/second", "/third"]
  end

  def create
    head :ok
  end
end
"#;
    let view = r#"
<%= form_with url: events_path do |f| %>
  <%= f.file_field :both, :direct_upload => true, "direct_upload" => "text" %>
  <%= f.file_field :ordered, direct_upload: @flags.shift, title: @flags.shift %>
  <%= f.file_field :replaced, "data-direct-upload-url" => @urls.shift, direct_upload: true %>
  <%= f.file_field :kept, "data-direct-upload-url" => @urls.shift, direct_upload: false %>
<% end %>
<p id="left"><%= @flags.length %> <%= @urls.join(",") %></p>
"#;
    emit_and_run::empty_app()
        .write("config/routes.rb", routes)
        .write("app/controllers/events_controller.rb", controller)
        .write("app/views/events/edit.html.erb", view)
        .run_ruby(
            r#"
url = 'data-direct-upload-url="http://localhost/rails/active_storage/direct_uploads"'
html = Views::Events.edit([true, false], ["/first", "/second", "/third"])
inputs = html.scan(/<input[^>]*type="file"[^>]*>/)
raise "expected 4 file inputs: #{html}" unless inputs.length == 4
both, ordered, replaced, kept = inputs

problems = []
problems << "both keys: #{both}" unless both.include?(url) && both.include?('direct_upload="text"') && !both.include?('direct_upload="true"')
problems << "flag read out of order: #{ordered}" unless ordered.include?(url) && ordered.include?('title="false"')
problems << "URL not replaced: #{replaced}" unless replaced.include?(url) && replaced.scan("data-direct-upload-url").length == 1
problems << "own URL lost: #{kept}" unless kept.include?('data-direct-upload-url="/second"')
problems << "evaluated other than once: #{html}" unless html.include?('<p id="left">0 /third</p>')
raise problems.join("\n") unless problems.empty?
"#,
        )
        .assert_passes();
}
