//! `Rails.application.message_verifier(name)`: a model signs a Hash that mixes
//! an Array, an Integer and an optional String, reads it back by purpose, and
//! rescues `InvalidSignature` from `verify`. The tokens are the bytes Rails
//! 8.1.4 mints under `load_defaults 8.1` with `secret_key_base = "test-secret"`.

pub const SOURCE: &str = r#"module Invitation
  def self.token(ids, inviter_id, note)
    payload = { "team_ids" => ids, "inviter_id" => inviter_id }
    payload["note"] = note if note
    verifier.generate(payload, purpose: :invitation)
  end

  def self.inviter(token, purpose)
    payload = verifier.verified(token, purpose: purpose)
    return -1 unless payload.is_a?(Hash)
    Integer(payload["inviter_id"], exception: false) || -2
  end

  def self.ids(token)
    payload = verifier.verified(token, purpose: :invitation)
    return "none" unless payload.is_a?(Hash) && payload["team_ids"].is_a?(Array)
    payload["team_ids"].map { |id| Integer(id, exception: false) }.join(",")
  end

  def self.note(token)
    payload = verifier.verified(token, purpose: :invitation)
    payload.is_a?(Hash) ? payload["note"].to_s : "none"
  end

  def self.checked(token, purpose)
    payload = verifier.verify(token, purpose: purpose)
    payload.is_a?(Hash) ? "valid" : "not a hash"
  rescue ActiveSupport::MessageVerifier::InvalidSignature => error
    error.message
  end

  def self.text(token)
    payload = verifier.verified(token)
    payload.is_a?(String) ? payload : "none"
  end

  def self.text_checked(token)
    payload = verifier.verify(token)
    payload.is_a?(String) ? payload : "not a string"
  rescue ActiveSupport::MessageVerifier::InvalidSignature => error
    error.message
  end

  def self.shown
    verifier.inspect
  end

  def self.verifier
    Rails.application.message_verifier("invitations")
  end
end
"#;

// Rails 8.1.4: `Rails.application.message_verifier("invitations")
// .generate({ "team_ids" => [3, 5], "inviter_id" => 7, "note" =>
// "FYI <b> & \"q\"\né" }, purpose: :invitation)`, and the same without the note.
pub const ASSERTIONS: &str = r##"
Rails.secret_key_base = "test-secret"
with_note = "eyJfcmFpbHMiOnsiZGF0YSI6eyJ0ZWFtX2lkcyI6WzMsNV0sImludml0ZXJfaWQiOjcsIm5vdGUiOiJGWUkgXHUwMDNjYlx1MDAzZSBcdTAwMjYgXCJxXCJcbsOpIn0sInB1ciI6Imludml0YXRpb24ifX0=--5c3f8358e0ce6eb4ee8fadb58d2acef3278cbf1a"
without_note = "eyJfcmFpbHMiOnsiZGF0YSI6eyJ0ZWFtX2lkcyI6WzNdLCJpbnZpdGVyX2lkIjo3fSwicHVyIjoiaW52aXRhdGlvbiJ9fQ==--cfd4ba7997c8c4dd3ee59290c7547d29c00bd46d"
minted = Invitation.token([3, 5], 7, "FYI <b> & \"q\"\né")
raise "token differs from rails: #{minted}" unless minted == with_note
minted = Invitation.token([3], 7, nil)
raise "token without note differs from rails: #{minted}" unless minted == without_note
raise "inviter" unless Invitation.inviter(with_note, :invitation) == 7
raise "inviter by string purpose" unless Invitation.inviter(with_note, "invitation") == 7
raise "other purpose" unless Invitation.inviter(with_note, :other) == -1
raise "tampered" unless Invitation.inviter(with_note + "x", :invitation) == -1
raise "ids" unless Invitation.ids(with_note) == "3,5"
raise "note" unless Invitation.note(with_note) == "FYI <b> & \"q\"\né"
raise "no note" unless Invitation.note(without_note) == ""
raise "verify" unless Invitation.checked(without_note, :invitation) == "valid"
raise "verify purpose" unless Invitation.checked(without_note, :other) == "mismatched purpose"
raise "verify digest" unless Invitation.checked("abc", :invitation) == "mismatched digest"
# Signed by Rails 8.1.4.1 over base64 that is not strict (`encoded + "--" +
# verifier.send(:generate_digest, encoded)`): Rails reads the URL-safe
# alphabet without padding, and rejects text that is not base64.
url_safe = "Ij8_PyI--e7715cafb61b7ffb945f0f8de611ff339a228685"
raise "url-safe" unless Invitation.text(url_safe) == "???"
raise "url-safe verify" unless Invitation.text_checked(url_safe) == "???"
raise "url-safe two bytes" unless Invitation.text("IsO_Ig--0ca79f34c5a0eb012c07831c7bc37fe7fbc41ae5") == "ÿ"
url_safe_envelope = "eyJfcmFpbHMiOnsiZGF0YSI6eyJ0ZWFtX2lkcyI6WzMsNV0sImludml0ZXJfaWQiOjcsIm5vdGUiOiI_Pz8ifSwicHVyIjoiaW52aXRhdGlvbiJ9fQ--a6b18af30afcabae0b8e3244a7c3bde02595a7b0"
raise "url-safe envelope" unless Invitation.inviter(url_safe_envelope, :invitation) == 7
raise "url-safe envelope note" unless Invitation.note(url_safe_envelope) == "???"
raise "malformed" unless Invitation.text_checked("M!Q==--11c6b0d00c3b1f5bc3286e63b6258ced9cfcddee") == "invalid base64"
raise "padding" unless Invitation.text_checked("Ij8/PyI==--f05d8aa0772035406d5caeb414b635b558f3a9ed") == "invalid base64"
# Rails 8.1.4.1's MessageVerifier#inspect shows the class and an address, not the key.
shown = Invitation.shown
raise "inspect: #{shown}" unless shown.start_with?("#<ActiveSupport::MessageVerifier:0x") && shown.end_with?(">") && !shown.include?("@")
# Signed by Rails 8.1.4.1 over text that is not valid UTF-8. Rails rejects the
# message's encoding before it reads the digest.
invalid_encoding = "Ij8/PyI\xFF--c4ba75a1e0b175509a89eef38a8074d17730ccaa"
raise "invalid encoding: #{Invitation.text_checked(invalid_encoding)}" unless Invitation.text_checked(invalid_encoding) == "invalid message string"
raise "invalid encoding verified" unless Invitation.text(invalid_encoding) == "none"
puts "message_verifier passed"
"##;
