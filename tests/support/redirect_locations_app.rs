//! Where `redirect_to`, `redirect_back_or_to` and `url_from` go with a text from the request: `TEST` passes unchanged in the
//! same app under Rails 8.1.4.

use super::emit_and_run;

pub const TEST_PATH: &str = "test/controllers/outbound_controller_test.rb";

const CONTROLLER: &str = r##"class OutboundController < ApplicationController
  def to
    redirect_to params[:s].to_s
  rescue StandardError
    render plain: "refused"
  end

  def other
    redirect_to params[:s].to_s, allow_other_host: true
  rescue StandardError
    render plain: "refused"
  end

  def back
    redirect_back_or_to "/fallback"
  end

  def from
    render plain: url_from(params[:s].to_s).inspect
  end
end
"##;

const TEST: &str = r##"require "test_helper"

class OutboundControllerTest < ActionDispatch::IntegrationTest
  HERE = "http://www.example.com"

  # text, `redirect_to`, `redirect_to allow_other_host: true`, whether `url_from` takes it
  ROWS = [
    ["", HERE, HERE, false],
    ["/a", "#{HERE}/a", "#{HERE}/a", true],
    ["?q=1", "#{HERE}?q=1", "#{HERE}?q=1", false],
    ["a", nil, nil, false],
    ["evil.com", nil, nil, false],
    [".evil.com", nil, nil, false],
    ["@evil.com", nil, nil, false],
    [":8080/a", nil, nil, false],
    [" /a", nil, nil, false],
    ["//evil.com", nil, "//evil.com", false],
    ["/\\evil.com", nil, "#{HERE}/\\evil.com", false],
    ["\\\\evil.com", nil, nil, false],
    ["/\t/evil.com", nil, "#{HERE}/\t/evil.com", false],
    ["\t//evil.com", nil, nil, false],
    ["https:evil.com", nil, "https:evil.com", false],
    ["https:/evil.com", nil, "https:/evil.com", false],
    ["javascript:alert(1)", nil, "javascript:alert(1)", false],
    ["java\nscript:alert(1)", nil, nil, false],
    ["#{HERE}/a", "#{HERE}/a", "#{HERE}/a", true],
    ["https://www.example.com:8443/a", "https://www.example.com:8443/a", "https://www.example.com:8443/a", true],
    ["//www.example.com/a", "//www.example.com/a", "//www.example.com/a", true],
    ["http://WWW.example.com/a", nil, "http://WWW.example.com/a", false],
    ["#{HERE}.evil.com", nil, "#{HERE}.evil.com", false],
    ["#{HERE}@evil.com/", nil, "#{HERE}@evil.com/", false],
    ["#{HERE}\\@evil.com", nil, "#{HERE}\\@evil.com", false],
    ["http://evil.com#@www.example.com/", nil, "http://evil.com#@www.example.com/", false],
    ["http://evil.com@www.example.com/", "http://evil.com@www.example.com/", "http://evil.com@www.example.com/", true],
    ["/a\r\nX-Evil: 1", nil, "#{HERE}/aX-Evil: 1", false],
    ["/a\u0001b", nil, nil, false],
    ["/cards?ids[]=1", "#{HERE}/cards?ids[]=1", "#{HERE}/cards?ids[]=1", true],
    ["/a?q=<b> c", "#{HERE}/a?q=<b> c", "#{HERE}/a?q=<b> c", true],
    ["/a[1]", nil, "#{HERE}/a[1]", false],
    ["/a##b", nil, "#{HERE}/a##b", false],
    ["http://a@@www.example.com/", nil, "http://a@@www.example.com/", false],
    ["/a b", nil, "#{HERE}/a b", false],
    ["/a%zz", nil, "#{HERE}/a%zz", false]
  ].freeze

  def location(path, text)
    get path, params: { s: text }
    response.status == 302 ? response.headers["Location"] : nil
  end

  test "a text from the request redirects where Rails sends it" do
    ROWS.each do |text, to, other, _from|
      assert_equal [text, to], [text, location("/outbound/to", text)]
      assert_equal [text, other], [text, location("/outbound/other", text)]
    end
  end

  test "url_from answers a location on this host" do
    ROWS.each do |text, _to, _other, from|
      get "/outbound/from", params: { s: text }
      assert_equal((from ? text : nil).inspect, response.body)
    end
  end

  test "a referer on another host falls back" do
    get "/outbound/back", headers: { "HTTP_REFERER" => "http://evil.com/a" }
    assert_equal "#{HERE}/fallback", response.headers["Location"]
    get "/outbound/back", headers: { "HTTP_REFERER" => "#{HERE}/a" }
    assert_equal "#{HERE}/a", response.headers["Location"]
  end
end
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/routes.rb",
            "    resources :comments, only: [:create, :destroy]\n  end\n",
            "    resources :comments, only: [:create, :destroy]\n  end\n  %w[to other back from].each { |a| get \"/outbound/#{a}\" => \"outbound##{a}\" }\n",
        )
        .write("app/controllers/outbound_controller.rb", CONTROLLER)
        .write(TEST_PATH, TEST)
}
