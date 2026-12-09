# frozen_string_literal: true
require_relative "../test_helper"

# `Rails.application.message_verifier(name)` and the
# `ActiveSupport::MessageVerifier` it answers, against tokens Rails 8.1.4
# minted with `config.load_defaults 8.1` and `secret_key_base = "test-secret"`:
#
#   v = Rails.application.message_verifier("invitations")
#   v.generate({ "team_ids" => [3, 5], "inviter_id" => 7,
#                "note" => "FYI <b> & \"q\"\né" }, purpose: :invitation)
#   v.generate("plain <text>")
#   v.generate([1, nil, true], purpose: "x", expires_at: Time.utc(2100, 1, 2, 3, 4, 5))
#   v.generate(1, purpose: "x", expires_at: Time.utc(2001, 1, 2, 3, 4, 5))
#
# Ruby-family lanes only, like the cookie jar's verifier beside it.
class ActiveSupportMessageVerifierTest < Minitest::Test
  RAILS_INVITATION =
    "eyJfcmFpbHMiOnsiZGF0YSI6eyJ0ZWFtX2lkcyI6WzMsNV0sImludml0ZXJfaWQiOjcsIm5vdGUiOiJGWUkgXHUwMDNjYlx1MDAzZSBcdTAwMjYgXCJxXCJcbsOpIn0sInB1ciI6Imludml0YXRpb24ifX0=" \
    "--5c3f8358e0ce6eb4ee8fadb58d2acef3278cbf1a"
  RAILS_PLAIN = "InBsYWluIFx1MDAzY3RleHRcdTAwM2Ui--b99ae7d1590c6502502cef47854ba57fb5434b1b"
  RAILS_EXPIRES_2100 =
    "eyJfcmFpbHMiOnsiZGF0YSI6WzEsbnVsbCx0cnVlXSwiZXhwIjoiMjEwMC0wMS0wMlQwMzowNDowNS4wMDBaIiwicHVyIjoieCJ9fQ==" \
    "--ec2ae3605d0aa9ee3aaa60447505eed3a6768820"
  RAILS_EXPIRES_2100_MS =
    "eyJfcmFpbHMiOnsiZGF0YSI6WzEsbnVsbCx0cnVlXSwiZXhwIjoiMjEwMC0wMS0wMlQwMzowNDowNS4xMjNaIiwicHVyIjoieCJ9fQ==" \
    "--373a702bc7a512cb43b9ded912e990a58da3e6ee"
  RAILS_EXPIRED_2001 =
    "eyJfcmFpbHMiOnsiZGF0YSI6MSwiZXhwIjoiMjAwMS0wMS0wMlQwMzowNDowNS4wMDBaIiwicHVyIjoieCJ9fQ==" \
    "--8718278b0604a9c61e9e3e4ee5151e9c492f8ffe"
  # Signed by Rails 8.1.4.1 over text that is not valid UTF-8
  # (`encoded + "--" + verifier.send(:generate_digest, encoded)`).
  INVALID_ENCODING = "Ij8/PyI\xFF--c4ba75a1e0b175509a89eef38a8074d17730ccaa"

  def setup
    Rails.secret_key_base = "test-secret"
    Rails::Application::MESSAGE_VERIFIERS.clear
  end

  def test_generate_is_the_token_rails_mints
    payload = { "team_ids" => [3, 5], "inviter_id" => 7, "note" => "FYI <b> & \"q\"\né" }
    verifier = Rails.application.message_verifier("invitations")
    assert_equal RAILS_INVITATION, verifier.generate(payload, purpose: :invitation)
    assert_equal RAILS_PLAIN, verifier.generate("plain <text>")
    assert_equal RAILS_EXPIRES_2100, verifier.generate([1, nil, true], purpose: "x", expires_at: Time.utc(2100, 1, 2, 3, 4, 5))
    assert_equal RAILS_EXPIRES_2100_MS, verifier.generate([1, nil, true], purpose: "x", expires_at: Time.utc(2100, 1, 2, 3, 4, 5, 123_000))
    assert_equal RAILS_EXPIRED_2001, verifier.generate(1, purpose: "x", expires_at: Time.utc(2001, 1, 2, 3, 4, 5))
  end

  def test_generate_with_expires_in_round_trips_and_expires
    verifier = Rails.application.message_verifier("vquick/cli")
    fresh = verifier.generate("victor@v360.io", expires_in: 3600)
    assert_equal "victor@v360.io", verifier.verified(fresh)
    expired = verifier.generate("victor@v360.io", expires_in: -1)
    assert_nil verifier.verified(expired)
    err = assert_raises(ActiveSupport::MessageVerifier::InvalidSignature) { verifier.verify(expired) }
    assert_equal "expired", err.message
  end

  def test_verified_reads_rails_tokens
    verifier = Rails.application.message_verifier("invitations")
    payload = { "team_ids" => [3, 5], "inviter_id" => 7, "note" => "FYI <b> & \"q\"\né" }
    assert_equal payload, verifier.verified(RAILS_INVITATION, purpose: :invitation)
    assert_equal payload, verifier.verified(RAILS_INVITATION, purpose: "invitation")
    assert_equal "plain <text>", verifier.verified(RAILS_PLAIN)
    assert_equal [1, nil, true], verifier.verified(RAILS_EXPIRES_2100, purpose: "x")
  end

  def test_verified_answers_nil_for_every_rejection
    verifier = Rails.application.message_verifier("invitations")
    assert_nil verifier.verified(RAILS_INVITATION)
    assert_nil verifier.verified(RAILS_INVITATION, purpose: :other)
    assert_nil verifier.verified(RAILS_PLAIN, purpose: :invitation)
    assert_nil verifier.verified(RAILS_EXPIRED_2001, purpose: "x")
    assert_nil verifier.verified(RAILS_INVITATION + "x", purpose: :invitation)
    assert_nil verifier.verified("abc")
    assert_nil verifier.verified(nil)
    assert_nil verifier.verified(INVALID_ENCODING)
    assert_nil Rails.application.message_verifier("other").verified(RAILS_PLAIN)
  end

  def test_verify_raises_with_rails_reasons
    verifier = Rails.application.message_verifier("invitations")
    [
      [RAILS_INVITATION, nil, "mismatched purpose"],
      [RAILS_PLAIN, :invitation, "missing metadata"],
      [RAILS_EXPIRED_2001, "x", "expired"],
      ["abc", nil, "mismatched digest"],
      [nil, nil, "invalid message string"],
      ["\xFF", nil, "invalid message string"],
      [INVALID_ENCODING, nil, "invalid message string"],
    ].each do |token, purpose, reason|
      error = assert_raises(ActiveSupport::MessageVerifier::InvalidSignature) { verifier.verify(token, purpose: purpose) }
      assert_equal reason, error.message
    end
    assert_equal "plain <text>", verifier.verify(RAILS_PLAIN)
  end

  # Signed by Rails 8.1.4.1 over base64 that is not strict:
  # `encoded + "--" + verifier.send(:generate_digest, encoded)`.
  def test_verified_reads_url_safe_and_unpadded_base64_as_rails_does
    verifier = Rails.application.message_verifier("invitations")
    assert_equal "???", verifier.verified("Ij8_PyI--e7715cafb61b7ffb945f0f8de611ff339a228685")
    assert_equal "???", verifier.verified("Ij8_PyI=--f4f662409d498fbfa490ae3a47d4072493bb861f")
    assert_equal "???", verifier.verified("Ij8/PyI--01706d42c6b392b4c22479fc51ac52204b4b1940")
    assert_equal "ÿ", verifier.verify("IsO_Ig--0ca79f34c5a0eb012c07831c7bc37fe7fbc41ae5")
    envelope = "eyJfcmFpbHMiOnsiZGF0YSI6WzMsNV0sInB1ciI6Imludml0YXRpb24ifX0--7d4bb7cb6b1d924887934c02db914bfc04c0a43d"
    assert_equal [3, 5], verifier.verified(envelope, purpose: :invitation)
    assert_nil verifier.verified(envelope)
  end

  def test_malformed_base64_after_a_valid_digest_is_invalid_as_in_rails
    verifier = Rails.application.message_verifier("invitations")
    [
      "M!Q==--11c6b0d00c3b1f5bc3286e63b6258ced9cfcddee",
      "Ij8/PyI==--f05d8aa0772035406d5caeb414b635b558f3a9ed",
      "QR==--205791e03f3e01efe3fd07d515a71b5b14a136fc",
      "IjEi\n--3a37572ce71198c52c737158ca201300d46b2959",
    ].each do |token|
      assert_nil verifier.verified(token)
      error = assert_raises(ActiveSupport::MessageVerifier::InvalidSignature) { verifier.verify(token) }
      assert_equal "invalid base64", error.message
    end
  end

  # Rails 8.1.4.1's MessageVerifier#inspect, which leaves out the secret:
  # "#<#{self.class.name}:#{'%#016x' % (object_id << 1)}>".
  def test_inspect_shows_the_class_and_address_as_rails_does
    verifier = Rails.application.message_verifier("invitations")
    assert_equal "#<ActiveSupport::MessageVerifier:#{'%#016x' % (verifier.object_id << 1)}>", verifier.inspect
  end

  def test_one_verifier_per_name
    verifier = Rails.application.message_verifier("invitations")
    assert_same verifier, Rails.application.message_verifier("invitations")
    refute_same verifier, Rails.application.message_verifier("other")
  end
end
