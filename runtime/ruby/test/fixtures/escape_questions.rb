# frozen_string_literal: true
# The Strings escape_test.rb escapes. escape.txt holds RAILS' answers:
#
#     gem install rails -v 8.1.4.1
#     ruby -r./escape_questions -e 'puts EscapeQuestions.rails_rows' > escape.txt
#
# Do not hand-write an answer. Not asked: a String of invalid UTF-8, and `xml_name_escape` of a non-ASCII name (its comment says why).
module EscapeQuestions
  PIECES = [
    "&", "<", ">", "\"", "'", "&amp;", "&lt;", "&#39;", "&#x27;", "&#xZZ;", "&;", "<script>", "</script>", "]]>", "\\", "\\n",
    "</", "`", "${x}", "%41", "%2F", "%zz", "%", "_", "%20", "+", " ", "a", "1", "=", ";", "/", "?", "#", "@", "~", "!", "\r\n",
    "\n", "\r", "\t", "\0", "\e", "\u007f", "日本", "é", "😀", "\u00a0", "\u2028", "\u2029"
  ].freeze

  def self.texts
    rng = Random.new(20261227)
    (0..127).each_slice(8).map { |codes| codes.map(&:chr).join } + PIECES + Array.new(60) { Array.new(rng.rand(2..6)) { PIECES.sample(random: rng) }.join }
  end

  def self.rows(answers)
    answers.flat_map { |name, escape| texts.map { |text| "#{name} #{text.dump} => #{escape.call(text).to_s.dump}" } }
  end

  def self.rails_rows
    require "action_view"
    require "action_dispatch"
    require "active_record"
    require "action_dispatch/journey"
    ActiveSupport::JSON::Encoding.escape_js_separators_in_json = false
    view = Class.new { include ActionView::Helpers }.new
    paths = ActionDispatch::Journey::Router::Utils
    sql = Class.new { extend ActiveRecord::Sanitization::ClassMethods }
    rows(
      html: ->(s) { ERB::Util.html_escape(s) },
      html_once: ->(s) { ERB::Util.html_escape_once(s) },
      cdata: ->(s) { view.cdata_section(s) },
      javascript: ->(s) { view.escape_javascript(s) },
      json: ->(s) { ActiveSupport::JSON.encode(s) },
      json_escape: ->(s) { ERB::Util.json_escape(s) },
      query: ->(s) { { s => s }.to_query },
      url: ->(s) { ERB::Util.url_encode(s) },
      mailto: ->(s) { view.mail_to(s, "m", subject: "s" + s) },
      segment: ->(s) { paths.escape_segment(s) },
      fragment: ->(s) { paths.escape_fragment(s) },
      path: ->(s) { paths.escape_path(s) },
      like: ->(s) { sql.sanitize_sql_like(s) },
      like_with: ->(s) { sql.sanitize_sql_like(s, "!") }
    )
  end
end
