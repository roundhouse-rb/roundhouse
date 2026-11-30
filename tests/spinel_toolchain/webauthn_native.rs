//! WebAuthn on the Spinel lane: the tree's spinel-webauthn package (#2357).

use super::emit_and_run;

use super::webauthn_lib::WEBAUTHN_LIB;

/// WebAuthn runs natively on Spinel: the tree's spinel-webauthn package verifies a registration and a sign-in the gem's
/// software authenticator recorded, against the relying party the initializer's `WebAuthn.configure` sets, and a stale
/// challenge or a sign count that went backwards raises its `WebAuthn::Error`. The expected values are webauthn 3.4.3's
/// answers (the version the package answers as; 3.5's backup-flag check refuses this recorded assertion).
#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn webauthn_registers_and_signs_in_on_spinel() {
    emit_and_run::real_blog()
        .write("app/models/passkeys.rb", WEBAUTHN_LIB)
        .write(
            "config/initializers/webauthn.rb",
            "WebAuthn.configure do |config|\n  config.allowed_origins = [\"https://example.com\"]\n  config.rp_name = \"Example\"\n  config.rp_id = \"example.com\"\nend\n",
        )
        .write("test/models/passkeys_native_test.rb", PASSKEYS_NATIVE_TEST)
        .run_spin_test("test/passkeys_native_test.rb")
        .assert_passes();
}

const PASSKEYS_NATIVE_TEST: &str = r##"require "test_helper"

# A registration and a sign-in the webauthn 3.4.3 gem's FakeClient recorded (spinel-webauthn's own test data).
class PasskeysNativeTest < ActiveSupport::TestCase
  CH_CREATE = "Y2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2M"
  CH_OTHER = "eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHg"
  CH_GET = "Z2dnZ2dnZ2dnZ2dnZ2dnZ2dnZ2dnZ2dnZ2dnZ2dnZ2c"
  ES_PK = "pQMmIAEhWCCmEX8VmjXfX2LIuivf65kSmakB6yxEShKoMKsXv-VPbwECIlggj5vppS-mSLpEQex91_wXIFJD2jo7k6mERv4wSM0_lnY"
  REG_ES = {
    "type" => "public-key",
    "id" => "ldC3DEizHo_esjeZxX6T9A",
    "rawId" => "ldC3DEizHo_esjeZxX6T9A",
    "authenticatorAttachment" => "platform",
    "clientExtensionResults" => nil,
    "response" => {
      "attestationObject" => "o2NmbXRkbm9uZWdhdHRTdG10oGhhdXRoRGF0YViUo3mm9u6vuaVeN4wRgDTidR5oL6ufLTCrE9ISVYbOGUdBAAAAAGOrujuaeT54qVev6-r7sZ8AEJXQtwxIsx6P3rI3mcV-k_SlAyYgASFYIKYRfxWaNd9fYsi6K9_rmRKZqQHrLERKEqgwqxe_5U9vAQIiWCCPm-mlL6ZIukRB7H3X_BcgUkPaOjuTqYRG_jBIzT-Wdg",
      "clientDataJSON" => "eyJ0eXBlIjoid2ViYXV0aG4uY3JlYXRlIiwiY2hhbGxlbmdlIjoiWTJOalkyTmpZMk5qWTJOalkyTmpZMk5qWTJOalkyTmpZMk5qWTJOalkyTSIsIm9yaWdpbiI6Imh0dHBzOi8vZXhhbXBsZS5jb20ifQ",
      "transports" => ["internal"]
    }
  }
  GET_ES = {
    "type" => "public-key",
    "id" => "ldC3DEizHo_esjeZxX6T9A",
    "rawId" => "ldC3DEizHo_esjeZxX6T9A",
    "clientExtensionResults" => nil,
    "authenticatorAttachment" => "platform",
    "response" => {
      "clientDataJSON" => "eyJ0eXBlIjoid2ViYXV0aG4uZ2V0IiwiY2hhbGxlbmdlIjoiWjJkbloyZG5aMmRuWjJkbloyZG5aMmRuWjJkbloyZG5aMmRuWjJkbloyYyIsIm9yaWdpbiI6Imh0dHBzOi8vZXhhbXBsZS5jb20ifQ",
      "authenticatorData" => "o3mm9u6vuaVeN4wRgDTidR5oL6ufLTCrE9ISVYbOGUcRAAAAAQ",
      "signature" => "MEUCIQDYW_U8lNHs7vdRSbRpLkTxdNw6mh3RBE6nU7xt5CXj-QIgF5-fQ3pol8nDOlopDCpeVf8fKmYlU8uu9JaacpwmBw8",
      "userHandle" => "aGFuZGxlLWJ5dGVz"
    }
  }

  test "a recorded registration verifies, and a stale challenge raises" do
    assert_equal ["ldC3DEizHo_esjeZxX6T9A", ES_PK, 0], Passkeys.register(REG_ES, CH_CREATE)
    assert_equal "WebAuthn::ChallengeVerificationError", Passkeys.register(REG_ES, CH_OTHER)
  end

  test "a recorded sign-in verifies, and a sign count that went backwards raises" do
    assert_equal 1, Passkeys.sign_in(GET_ES, CH_GET, ES_PK, 0)
    assert_equal "WebAuthn::SignCountVerificationError", Passkeys.sign_in(GET_ES, CH_GET, ES_PK, 5)
  end
end
"##;

