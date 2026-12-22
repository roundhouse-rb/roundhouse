//! What a helper keeps in an instance variable is the request's. Rails
//! gives each request a view of its own; `@reader_line ||= …` was kept on
//! the helper module's singleton, so the first reader's answer was given
//! to everyone after them. A variable the controller sets, in an action or
//! a filter's block, is the one a helper reads, even where another
//! controller has a method of that name, and one named like what the
//! runtime's controller keeps (`@session`) is not that. A broadcast's view
//! is its own too, and so is that of a mail with no request behind it. What
//! a `def self.` of the module keeps stays with it, and so does what a
//! `module_function` or `extend self` method keeps under a name that nothing
//! reads, where the app calls that module by name, from a view or in the
//! module itself. One that is only called bare keeps it with the request, and
//! reads the controller's variables all the same.
//!
//! Also: a private helper that another helper calls, and a concern whose
//! bare call names a method, an attribute or a column of the model including
//! it, where a helper has the same name. The tests pass unchanged in the generated blog
//! on Rails 8.1 (`bin/rails test`).

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/helpers/readers_helper.rb",
            r##"module ReadersHelper
  def reader_line
    @reader_line ||= "read by #{reader_name}"
  end

  def session_line
    @session ||= "session of #{reader_name}"
  end

  def tone_line = "#{@tone ||= "plain"} and #{@size ||= "small"}"

  def self.places = @places ||= {}
  def place_names = ReadersHelper.places.keys.join(" ")

  def shout_count(article)
    @shout_counts ||= {}
    @shout_counts[article.id] = (@shout_counts[article.id] || 0) + 1
    @shout_counts.size
  end

  def tagged = "tags: #{@tags.join(", ")}"

  def once
    return "again" if instance_variable_defined?(:@once)
    @once = true
    "once"
  end

  def kept(name) = instance_variable_get("@kept_#{name}") || instance_variable_set("@kept_#{name}", "#{name} of #{reader_name}")

  def headline
    "the helper's headline"
  end

  def body = "the helper's body"
  def note = "the helper's note"
  def mood = "the helper's mood"

  private
    def reader_name
      params[:reader].to_s
    end
end
"##,
        )
        .write(
            "app/models/concerns/headlined.rb",
            r##"module Headlined
  extend ActiveSupport::Concern

  def announced
    "now: #{headline}, #{body}, #{note}, #{mood}"
  end
end
"##,
        )
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  include Headlined\n\n  attr_accessor :note\n  attribute :mood, :string, default: \"the model's mood\"\n\n  def headline\n    \"the model's #{title}\"\n  end\n\n",
        )
        .edit(
            "app/views/articles/show.html.erb",
            "<% content_for :title, \"Showing article\" %>\n",
            "<% content_for :title, \"Showing article\" %>\n<p><%= reader_line %>, <%= reader_line %>, <%= session_line %>, <%= shout_count(@article) %>, <%= tagged %>, <%= headline %>, <%= @article.announced %></p>\n<p><%= tone_line %>, <%= place_names %>, <%= BadgesHelper.badge(:home) %>, <%= stamp %>, <%= visit %>, <%= echo %>, <%= once %>, <%= once %>, <%= kept(:copy) %></p>\n",
        )
        .edit(
            "app/controllers/articles_controller.rb",
            "  def show\n",
            "  before_action(only: :show) { @tone = \"loud\" }\n\n  def show\n    @tags = [ \"new\", \"long\" ]\n    @size, @article.note = \"large\", \"the model's note\"\n",
        )
        .write(
            "app/helpers/badges_helper.rb",
            "module BadgesHelper\n  module_function\n\n  def badges = @badges ||= {}\n  def badge(name) = \"badge #{badges[name]}\"\nend\n",
        )
        .write(
            "app/helpers/stamps_helper.rb",
            "module StampsHelper\n  module_function\n\n  def stamp = @stamp ||= \"stamped for #{stamped_for}\"\n  def stamped_for = params[:reader].to_s\nend\n",
        )
        .write(
            "app/helpers/visits_helper.rb",
            "module VisitsHelper\n  module_function\n\n  def visits = @visits ||= []\n  def visit = \"visit #{VisitsHelper.visits.push(:one).size}\"\nend\n",
        )
        .write("app/helpers/echo_helper.rb", "module EchoHelper\n  extend self\n\n  def echo = @echo ||= \"echo of #{params[:reader]}, #{@tone}\"\nend\n")
        .write(
            "app/models/reading.rb",
            "class Reading\n  attr_reader :session\n\n  def initialize(session)\n    @session = session\n  end\nend\n",
        )
        .write(
            "app/controllers/labels_controller.rb",
            "class LabelsController < ApplicationController\n  def index\n    render plain: tags\n  end\n\n  private\n    def tags = \"none\"\nend\n",
        )
        .write(
            "test/controllers/readers_controller_test.rb",
            r##"require "test_helper"

class ReadersControllerTest < ActionDispatch::IntegrationTest
  test "each request has its own answer" do
    one = Article.create!(title: "First", body: "A body long enough.")
    two = Article.create!(title: "Second", body: "A body long enough.")
    ReadersHelper.places["home"] = "/"
    BadgesHelper.badges[:home] = "H"
    get "/articles/#{one.id}?reader=ann"
    assert_includes response.body, "read by ann, read by ann, session of ann, 1, tags: new, long, the helper"
    assert_includes response.body, "s First, A body long enough., the model"
    assert_includes response.body, "s note, the model"
    assert_not_includes response.body, "the helper's note"
    assert_includes response.body, "<p>loud and large, home, badge H, stamped for ann, visit 1, echo of ann, loud, once, again, copy of ann</p>"
    get "/articles/#{two.id}?reader=bob"
    assert_includes response.body, "read by bob, read by bob, session of bob, 1, tags: new, long, the helper"
    assert_not_includes response.body, "read by ann"
    assert_includes response.body, "<p>loud and large, home, badge H, stamped for bob, visit 2, echo of bob, loud, once, again, copy of bob</p>"
  end
end
"##,
        )
}

#[test]
fn a_helper_keeps_nothing_from_one_request_to_the_next() {
    app().run_test("test/controllers/readers_controller_test.rb").assert_passes();
}

#[test]
fn a_mail_sent_with_no_request_behind_it_has_what_a_helper_keeps() {
    app()
        .write(
            "app/helpers/signed_helper.rb",
            "module SignedHelper\n  def signature(name) = @signature ||= \"the \" + name\nend\n",
        )
        .write(
            "app/mailers/reader_mailer.rb",
            "class ReaderMailer < ApplicationMailer\n  helper SignedHelper\n\n  def welcome(from)\n    @from = from\n    mail(to: \"reader@example.com\", subject: \"Welcome\")\n  end\nend\n",
        )
        .write("app/views/reader_mailer/welcome.text.erb", "Welcome from <%= signature(@from) %>, <%= signature('nobody') %>\n")
        .write(
            "test/models/reader_mailer_test.rb",
            r##"require "test_helper"

class ReaderMailerTest < ActiveSupport::TestCase
  test "a helper of the mail" do
    assert_includes ReaderMailer.welcome("editors").body.to_s, "Welcome from the editors, the editors"
    assert_includes ReaderMailer.welcome("printers").body.to_s, "Welcome from the printers, the printers"
  end
end
"##,
        )
        .run_test("test/models/reader_mailer_test.rb")
        .assert_passes();
}

/// A broadcast renders through a controller of its own, not the request's
/// or another broadcast's.
#[test]
fn each_broadcast_has_what_its_own_view_keeps() {
    app()
        .write("app/helpers/totals_helper.rb", "module TotalsHelper\n  def article_total = @article_total ||= Article.count\nend\n")
        .edit(
            "app/models/article.rb",
            "  include Headlined\n",
            "  include Headlined\n  after_create_commit -> { broadcast_append_to \"totals\", target: \"totals\" }\n",
        )
        .write("app/views/articles/_article.html.erb", "<b>total <%= article_total %></b>\n")
        .write(
            "test/models/totals_test.rb",
            r##"require "test_helper"

class TotalsTest < ActiveSupport::TestCase
  include ActionCable::TestHelper

  test "each broadcast counts for itself" do
    before = Article.count
    Article.create!(title: "First", body: "A body long enough.")
    Article.create!(title: "Second", body: "A body long enough.")
    totals = broadcasts("totals").map { |said| said[/total \d+/] }
    assert_equal [ "total #{before + 1}", "total #{before + 2}" ], totals
  end
end
"##,
        )
        .run_test("test/models/totals_test.rb")
        .assert_passes();
}
