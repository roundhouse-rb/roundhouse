# frozen_string_literal: true
require_relative "../test_helper"

# The body behind `ERB::Util.json_escape`. The expected text is what
# ActiveSupport 8.1.4's `ERB::Util.json_escape` answers for the same input.
class ActiveSupportJsonEscapeTest < Minitest::Test
  def test_escapes_html_entities_and_js_line_separators
    json = "{\"a\":\"<b>&\u2028\u2029'\"}"
    assert_equal "{\"a\":\"\\u003cb\\u003e\\u0026\\u2028\\u2029'\"}", ActiveSupport.json_escape(json)
  end

  def test_keeps_existing_escapes
    json = "{\"text\":\"\\n\\u003c\\\"é\"}"
    assert_equal json, ActiveSupport.json_escape(json)
  end
end
