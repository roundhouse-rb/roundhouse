//! A private helper is called as `Helper.send(:name, ...)` in the emitted Ruby. The escape check reads the helper's
//! own name through that `send`: a plain-String helper stays escaped, an element helper does not.

use super::emit_and_run;

#[test]
fn a_private_helper_s_plain_string_stays_escaped() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n  layout false\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/inbox\", to: \"inboxes#show\"\nend\n")
        .write(
            "app/controllers/inboxes_controller.rb",
            "class InboxesController < ApplicationController\n  def show\n    @name = params[:name].to_s\n  end\nend\n",
        )
        .write(
            "app/helpers/inbox_helper.rb",
            "module InboxHelper\n  private\n\n  def inbox_label(name)\n    \"inbox:#{name}\"\n  end\n\n  def inbox_badge(name)\n    content_tag(:b, name)\n  end\nend\n",
        )
        .write(
            "app/views/inboxes/show.html.erb",
            "<p id=\"label\"><%= inbox_label(@name) %></p>\n<p id=\"badge\"><%= inbox_badge(@name) %></p>\n",
        )
        .run_ruby(
            r##"require "uri"
status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/inbox",
  "QUERY_STRING" => URI.encode_www_form(name: "<i>x</i>"),
  "HTTP_HOST" => "localhost",
)
html = body.join
raise "status #{status}" unless status == 200
raise "label not escaped: #{html}" unless html.include?(%(<p id="label">inbox:&lt;i&gt;x&lt;/i&gt;</p>))
raise "badge escaped: #{html}" unless html.include?(%(<p id="badge"><b>&lt;i&gt;x&lt;/i&gt;</b></p>))
puts "ok"
"##,
        )
        .assert_passes();
}

/// A public helper answering a String method on a String (`name.upcase`) is a plain String Rails escapes; it rendered
/// the request's markup, because an app helper the classifier could not read counted as safe. An element `+` a
/// String (`SafeBuffer#+`) is still not escaped twice.
#[test]
fn a_public_helper_s_unmarked_string_stays_escaped() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n  layout false\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/shout\", to: \"shouts#show\"\nend\n")
        .write(
            "app/controllers/shouts_controller.rb",
            "class ShoutsController < ApplicationController\n  def show\n    @name = params[:name].to_s\n  end\nend\n",
        )
        .write(
            "app/helpers/shouts_helper.rb",
            "module ShoutsHelper\n  def shout(name)\n    name.upcase.strip\n  end\n\n  def framed(name)\n    content_tag(:b, name) + \"!\"\n  end\nend\n",
        )
        .write(
            "app/views/shouts/show.html.erb",
            "<p id=\"shout\"><%= shout(@name) %></p>\n<p id=\"framed\"><%= framed(@name) %></p>\n",
        )
        .run_ruby(
            r##"require "uri"
status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/shout",
  "QUERY_STRING" => URI.encode_www_form(name: "<i>x</i>"),
  "HTTP_HOST" => "localhost",
)
html = body.join
raise "status #{status}" unless status == 200
raise "shout not escaped: #{html}" unless html.include?(%(<p id="shout">&lt;I&gt;X&lt;/I&gt;</p>))
raise "framed escaped twice: #{html.inspect}" unless html.include?(%(<p id="framed"><b>&lt;i&gt;x&lt;/i&gt;</b>!</p>))
puts "ok"
"##,
        )
        .assert_passes();
}

/// campfire's `message_presentation`: a `case` whose every arm answers a SafeBuffer (an element, `sanitize`), and a
/// `rescue` answering `""`, which escaping leaves as it is. Its sanitized markup is not escaped a second time.
#[test]
fn a_helper_whose_arms_and_rescue_answer_safe_buffers_is_not_escaped_twice() {
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\n  layout false\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/say\", to: \"says#show\"\nend\n")
        .write(
            "app/controllers/says_controller.rb",
            "class SaysController < ApplicationController\n  def show\n    @body = params[:body].to_s\n  end\nend\n",
        )
        .write(
            "app/helpers/says_helper.rb",
            "module SaysHelper\n  def presented(body)\n    case body\n    when \"\"\n      content_tag(:i, \"empty\")\n    else\n      sanitize(body)\n    end\n  rescue StandardError\n    \"\"\n  end\nend\n",
        )
        .write("app/views/says/show.html.erb", "<p id=\"said\"><%= presented(@body) %></p>\n")
        .run_ruby(
            r##"require "uri"
status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/say",
  "QUERY_STRING" => URI.encode_www_form(body: "<b>hi</b><script>x</script>"),
  "HTTP_HOST" => "localhost",
)
html = body.join
raise "status #{status}" unless status == 200
raise "sanitized markup escaped: #{html.inspect}" unless html.include?(%(<p id="said"><b>hi</b>))
raise "script kept: #{html.inspect}" if html.include?("<script>")
puts "ok"
"##,
        )
        .assert_passes();
}
