//! A service that broadcasts for a record it is given, with turbo-rails 2.0.23's answers under Rails 8.1.4.

use super::emit_and_run;

/// A service and a controller's record ask for the broadcast, by type rather than by a model's own body.
pub fn overlay() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/services/sender.rb",
            r##"class Sender
  def self.award(badge)
    badge.broadcast_replace
    badge.broadcast_remove_to "b"
    badge.broadcast_append_to badge, :shelf
    badge.broadcast_update_to "b", target: [badge, :edit], html: "e"
  end

  def self.nobody
    article = Article.find_by(title: "no such title")
    article.broadcast_update_to "n", target: "x", html: "text"
  end

  def self.pin(article)
    text = +"old"
    Pin.new.broadcast_append_to "p", html: "x"
    article.broadcast_update_later_to "p", target: "t", html: "is #{text}"
    article.broadcast_replace_later_to "p", target: "t", partial: "notes/line", locals: { mark: text.upcase }
    text << "er"
  end

  def self.render(article)
    article.broadcast_render_to "r", partial: "notes/frag", locals: { mark: "?" }
  end

  def self.later(article)
    article.broadcast_update_later_to "s", target: "x", partial: "notes/line", locals: { mark: "*" }
  end

  def self.run(article)
    article.broadcast_remove_to "s"
    article.broadcast_update_to "s", target: "x", html: "text"
    article.broadcast_append_to "s", html: "a"
    article.broadcast_prepend_to "s", targets: ".n", html: "b"
    article.broadcast_replace_to article, :list, html: "c"
    article.broadcast_action_to "s", action: "flash", html: "d", attributes: { "data-a": 1 }
    article.broadcast_before_to "s", target: [article, :row], html: "e"
    article.broadcast_append html: "f"
    article.broadcast_remove
    article.broadcast_replace_to "s", partial: "notes/line", locals: { mark: "!" }
    article.broadcast_render_to "s", partial: "notes/frag", locals: { mark: "?" }
  end
end
"##,
        )
        .write(
            "app/models/badge.rb",
            "class Badge\n  include ActiveModel::Model\n  include Turbo::Broadcastable\n\n  attr_accessor :id, :name\n\n  def to_param\n    \"badge:#{id}\"\n  end\n\n  def to_partial_path\n    \"badges/badge\"\n  end\nend\n",
        )
        .write(
            "app/models/pin.rb",
            "class Pin < ApplicationRecord\n  self.table_name = \"articles\"\n\n  def self.broadcast_target_default\n    \"pinned\"\n  end\nend\n",
        )
        .write("app/views/badges/_badge.html.erb", "<b><%= badge.name %></b>\n")
        .write("app/views/notes/_line.html.erb", "<i><%= article.title %><%= mark %></i>\n")
        .write("app/views/notes/_frag.turbo_stream.erb", "<%= turbo_stream.remove article %><b><%= mark %></b>\n")
        .write(
            "app/controllers/senders_controller.rb",
            "class SendersController < ApplicationController\n  def show\n    @article = Article.find(params[:id])\n    @article.broadcast_append_to \"c\", html: \"a\"\n    @article.broadcast_replace_to \"c\", html: \"b\"\n    head :ok\n  end\nend\n",
        )
        .edit("config/routes.rb", "Rails.application.routes.draw do\n", "Rails.application.routes.draw do\n  resources :senders, only: :show\n")
        .write(
            "test/controllers/senders_controller_test.rb",
            r##"require "test_helper"

class SendersControllerTest < ActionDispatch::IntegrationTest
  include ActionCable::TestHelper

  test "what a controller's broadcasts name" do
    article = articles(:one)
    get sender_url(article)
    assert_response :ok
    assert_equal [
      %(<turbo-stream action="append" target="articles"><template>a</template></turbo-stream>),
      %(<turbo-stream action="replace" target="article_#{article.id}"><template>b</template></turbo-stream>)
    ], broadcasts("c").map { |sent| JSON.parse(sent) }
  end
end
"##,
        )
        .write(
            "test/channels/sender_test.rb",
            r##"require "test_helper"

class SenderTest < ActionCable::Channel::TestCase
  include ActiveJob::TestHelper
  include Turbo::Broadcastable::TestHelper

  test "what a broadcast for later is given is the call's" do
    article = articles(:one)
    Sender.pin(article)
    assert_equal [%(<turbo-stream action="append" target="pinned"><template>x</template></turbo-stream>)],
      broadcasts("p").map { |sent| JSON.parse(sent) }
    perform_enqueued_jobs
    assert_equal [
      %(<turbo-stream action="update" target="t"><template>is old</template></turbo-stream>),
      %(<turbo-stream action="replace" target="t"><template><i>#{article.title}OLD</i>\n</template></turbo-stream>)
    ], broadcasts("p").map { |sent| JSON.parse(sent) }.last(2)
  end

  test "a broadcast asked of nil" do
    raised = assert_raises(NoMethodError) { Sender.nobody }
    assert_includes raised.message, "broadcast_update_to"
    assert_equal [], broadcasts("n")
  end

  test "a class that is no record" do
    Sender.award(Badge.new(id: 3, name: "gold"))
    Sender.award(Badge.new(name: "new"))
    assert_equal [%(<turbo-stream action="replace" target="badge_3"><template><b>gold</b>\n</template></turbo-stream>)],
      broadcasts("badge:3").map { |sent| JSON.parse(sent) }
    assert_equal [%(<turbo-stream action="append" target="badges"><template><b>gold</b>\n</template></turbo-stream>)],
      broadcasts("badge:3:shelf").map { |sent| JSON.parse(sent) }
    assert_equal [
      %(<turbo-stream action="remove" target="badge_3"></turbo-stream>),
      %(<turbo-stream action="update" target="edit_badge_3"><template>e</template></turbo-stream>),
      %(<turbo-stream action="remove" target="new_badge"></turbo-stream>),
      %(<turbo-stream action="update" target="edit_badge"><template>e</template></turbo-stream>)
    ], broadcasts("b").map { |sent| JSON.parse(sent) }
  end

  test "the elements a rendered stream holds" do
    article = articles(:one)
    Sender.render(article)
    assert_equal "remove", capture_turbo_stream_broadcasts("r").first["action"]
  end

  test "a broadcast for later is a job's" do
    article = articles(:one)
    Sender.later(article)
    assert_equal [], broadcasts("s")
    perform_enqueued_jobs { Sender.later(article) }
    assert_includes broadcasts("s").map { |sent| JSON.parse(sent) }, %(<turbo-stream action="update" target="x"><template><i>#{article.title}*</i>\n</template></turbo-stream>)
  end

  test "what a service's broadcasts send" do
    article = articles(:one)
    id = article.id
    own = article.to_gid_param
    Sender.run(article)
    assert_equal [
      %(<turbo-stream action="remove" target="article_#{id}"></turbo-stream>),
      %(<turbo-stream action="update" target="x"><template>text</template></turbo-stream>),
      %(<turbo-stream action="append" target="articles"><template>a</template></turbo-stream>),
      %(<turbo-stream action="prepend" targets=".n"><template>b</template></turbo-stream>),
      %(<turbo-stream data-a="1" action="flash" target="articles"><template>d</template></turbo-stream>),
      %(<turbo-stream action="before" target="row_article_#{id}"><template>e</template></turbo-stream>),
      %(<turbo-stream action="replace" target="article_#{id}"><template><i>#{article.title}!</i>\n</template></turbo-stream>),
      %(<turbo-stream action="remove" target="article_#{id}"></turbo-stream><b>?</b>\n)
    ], broadcasts("s").map { |sent| JSON.parse(sent) }
    assert_equal [%(<turbo-stream action="replace" target="article_#{id}"><template>c</template></turbo-stream>)],
      broadcasts("#{own}:list").map { |sent| JSON.parse(sent) }
    assert_equal [
      %(<turbo-stream action="append" target="articles"><template>f</template></turbo-stream>),
      %(<turbo-stream action="remove" target="article_#{id}"></turbo-stream>)
    ], broadcasts(own).map { |sent| JSON.parse(sent) }
  end
end
"##,
        )
}

pub const TEST: &str = "test/channels/sender_test.rb";
pub const CONTROLLER_TEST: &str = "test/controllers/senders_controller_test.rb";
