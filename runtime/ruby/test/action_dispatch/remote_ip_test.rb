# frozen_string_literal: true
# ActionDispatch::RemoteIp against Rails' own answers (`fixtures/remote_ip_questions.rb` says how to regenerate them).
require_relative "../test_helper"
require_relative "../../action_dispatch/remote_ip"
require_relative "../fixtures/remote_ip_questions"

class RemoteIpTest < Minitest::Test
  FIXTURE = File.readlines(File.join(__dir__, "..", "fixtures", "remote_ip.txt"), chomp: true).freeze

  def test_every_answer_is_rails
    rows = RemoteIpQuestions.rows { |peer, header| ActionDispatch::RemoteIp.resolve(peer, header) }
    assert_equal FIXTURE.length, rows.length
    assert_empty FIXTURE.zip(rows).reject { |want, got| want == got }.first(10)
  end
end
