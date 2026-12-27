# frozen_string_literal: true
# Every escape against Rails' own answers (`fixtures/escape_questions.rb` says how to regenerate them).
require_relative "test_helper"
require_relative "../active_support_ext"
require_relative "../json_builder"
require_relative "../action_view/view_helpers"
require_relative "../action_view/view_helpers_ext"
require_relative "../action_dispatch/router"
require_relative "../active_record"
require_relative "fixtures/escape_questions"

class EscapeTest < Minitest::Test
  FIXTURE = File.readlines(File.join(__dir__, "fixtures", "escape.txt"), chomp: true).freeze

  def test_every_answer_is_rails
    view = ActionView::ViewHelpers
    rows = EscapeQuestions.rows(
      html: ->(s) { view.html_escape(s) },
      html_once: ->(s) { view.html_escape_once(s) },
      cdata: ->(s) { view.cdata_section(s) },
      javascript: ->(s) { view.escape_javascript(s) },
      json: ->(s) { JsonBuilder.encode_value(s) },
      json_escape: ->(s) { ActiveSupport.json_escape(s) },
      query: ->(s) { view.to_query({ s => s }) },
      url: ->(s) { view.erb_url_encode(s) },
      mailto: ->(s) { view.mail_to(s, "m", { subject: "s" + s }) },
      segment: ->(s) { view.escape_segment(s) },
      fragment: ->(s) { view.escape_fragment(s) },
      path: ->(s) { ActionDispatch::Router.escape_path(s) },
      like: ->(s) { ActiveRecord::Base.sanitize_sql_like(s) },
      like_with: ->(s) { ActiveRecord::Base.sanitize_sql_like(s, "!") }
    )
    assert_equal FIXTURE.length, rows.length
    assert_empty FIXTURE.zip(rows).reject { |want, got| want == got }.first(10)
  end
end
