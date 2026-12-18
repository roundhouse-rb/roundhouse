# frozen_string_literal: true
require "minitest/autorun"
require_relative "../test_helper"

class AuthenticityTokenTest < Minitest::Test
  def setup
    ActionController::Current.controller = ActionController::Base.new
  end

  def teardown
    ActionController::Current.controller = nil
    ActionController::Current.request = nil
  end

  def test_masked_token_differs_from_the_session_secret_and_verifies
    first = ActionController::AuthenticityToken.masked
    second = ActionController::AuthenticityToken.masked
    secret = ActionController::Current.session[:_csrf_token].to_s
    refute_equal "", first
    refute_equal "", second
    refute_equal first, second
    refute_equal first, secret
    assert ActionController::AuthenticityToken.valid?(first, secret)
    assert ActionController::AuthenticityToken.valid?(second, secret)
    assert ActionController::AuthenticityToken.valid?(secret, secret)
  end

  def test_a_foreign_or_empty_token_is_refused
    ActionController::AuthenticityToken.masked
    secret = ActionController::Current.session[:_csrf_token].to_s
    refute ActionController::AuthenticityToken.valid?("", secret)
    refute ActionController::AuthenticityToken.valid?(secret.reverse, secret)
    refute ActionController::AuthenticityToken.valid?("!!!!", secret)
    refute ActionController::AuthenticityToken.valid?(secret, "")
  end

  # The XOR on bytes a random pad can hold: all zeros against all ones, and
  # a NUL at the first, a middle and the last byte beside high bytes (a copy
  # sized up to the first NUL would lose the tail). The pad comes back as it
  # was.
  def test_xor_of_fixed_vectors
    zero = ("\0" * 32).b
    full = ("\xFF" * 32).b
    assert_equal full.bytes, ActionController::AuthenticityToken.xor(zero, full).bytes
    secret = ("\x0F" * 32).b
    [
      ("\0" + ("\x80" * 31)).b,
      (("\x80" * 15) + "\0" + ("\x7F" * 16)).b,
      (("\xFF" * 31) + "\0").b,
    ].each do |pad|
      before = pad.bytes
      got = ActionController::AuthenticityToken.xor(pad, secret)
      assert_equal before.map { |x| x ^ 0x0F }, got.bytes
      assert_equal 32, got.bytesize
      assert_equal before, pad.bytes
    end
  end

  def test_view_helpers_read_the_masked_token
    token = ActionView::ViewHelpers.form_authenticity_token
    secret = ActionController::Current.session[:_csrf_token].to_s
    assert ActionController::AuthenticityToken.valid?(token, secret)
    tags = ActionView::ViewHelpers.csrf_meta_tags
    assert_includes tags, %(name="csrf-token")
    hidden = ActionView::ViewHelpers.csrf_token_hidden_input
    assert_includes hidden, %(name="authenticity_token")
    hidden_token = hidden[/value="([^"]+)"/, 1]
    refute_equal secret, hidden_token
    assert ActionController::AuthenticityToken.valid?(hidden_token, secret)
  end

  # Rails' per-form tokens: the HMAC of the form's path and method under the session secret, which passes only for
  # that path and method, never as the page's token.
  def test_a_form_token_passes_only_for_its_path_and_method
    token = ActionController::AuthenticityToken.masked_for("https://example.com/stories/x1/save/?a=1#f", "post")
    secret = ActionController::Current.session[:_csrf_token].to_s
    assert ActionController::AuthenticityToken.valid_for?(token, secret, "/stories/x1/save", "POST")
    assert ActionController::AuthenticityToken.valid_for?(token, secret, "/stories/x1/save/", "post")
    refute ActionController::AuthenticityToken.valid_for?(token, secret, "/logout", "POST")
    refute ActionController::AuthenticityToken.valid_for?(token, secret, "/stories/x1/save", "DELETE")
    refute ActionController::AuthenticityToken.valid?(token, secret)
    global = ActionController::AuthenticityToken.masked
    refute ActionController::AuthenticityToken.valid_for?(global, secret, "/stories/x1/save", "POST")
  end

  def test_a_form_token_unmasks_to_rails_per_form_hmac
    require "openssl"
    token = ActionController::AuthenticityToken.masked_for("/settings", "patch")
    raw = ActionController::AuthenticityToken.decode(ActionController::Current.session[:_csrf_token].to_s)
    expected = OpenSSL::HMAC.digest("SHA256", raw, "/settings#patch")
    assert_equal expected.bytes, ActionController::AuthenticityToken.unmask(token).bytes
  end

  def test_button_to_carries_the_token_of_its_own_form
    html = ActionView::ViewHelpers.button_to("Hide", "/stories/x1/hide", method: :delete)
    token = html[/name="authenticity_token" value="([^"]+)"/, 1]
    secret = ActionController::Current.session[:_csrf_token].to_s
    assert ActionController::AuthenticityToken.valid_for?(token, secret, "/stories/x1/hide", "DELETE")
    refute ActionController::AuthenticityToken.valid_for?(token, secret, "/stories/x1/hide", "POST")
    page = ActionView::ViewHelpers.csrf_token_hidden_input_for("", "post")[/value="([^"]+)"/, 1]
    assert ActionController::AuthenticityToken.valid?(page, secret)
  end

  def test_verification_reads_the_path_off_the_request_when_the_controller_has_none
    token = ActionController::AuthenticityToken.masked_for("/stories/x1/save", "post")
    secret = ActionController::Current.session[:_csrf_token].to_s
    req = ActionDispatch::Request.new
    req.path = "/stories/x1/save"
    ActionController::Current.request = req
    assert ActionController.csrf_per_form_valid?(token, secret, "", "POST")
    req.path = "/logout"
    refute ActionController.csrf_per_form_valid?(token, secret, "", "POST")
  end

  def test_an_action_path_is_the_url_path_alone
    at = ActionController::AuthenticityToken
    assert_equal "/save", at.action_path("/save?return_to=https://example.com/done")
    assert_equal "/save", at.action_path("//example.com/save/")
    assert_equal "/save", at.action_path("https://example.com/save#x")
    assert_equal "", at.action_path("https://example.com")
    req = ActionDispatch::Request.new
    req.path = "/settings/edit"
    ActionController::Current.request = req
    assert_equal "/settings/edit/save", at.action_path("save")
    assert_equal "/settings/edit/save", at.action_path("./save")
  end

  # The runtime `form_with`'s GET form still posts (Rails' writes method="get" and no token), so the token it carries
  # must pass for POST.
  def test_a_get_form_that_posts_carries_posts_token
    html = ActionView::ViewHelpers.form_with(url: "/search", method: :get)
    token = html[/name="authenticity_token" value="([^"]+)"/, 1]
    secret = ActionController::Current.session[:_csrf_token].to_s
    assert ActionController::AuthenticityToken.valid_for?(token, secret, "/search", "POST")
  end

  # Rails' GET `button_to` is a GET form: no token input, so no session token minted for it.
  def test_a_get_button_carries_no_token
    html = ActionView::ViewHelpers.button_to("Go", "/search", method: :get)
    assert_equal %(<form class="button_to" method="get" action="/search"><button type="submit">Go</button></form>), html
    assert_nil ActionController::Current.session[:_csrf_token]
  end
end
