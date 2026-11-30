//! The passkey library the WebAuthn tests build on, the Ruby lane's (emit_and_run) and the Spinel lane's (spinel_toolchain).

pub const WEBAUTHN_LIB: &str = "class Passkeys
  def self.registration_options(handle, existing)
    WebAuthn::Credential.options_for_create(
      user: { id: handle, name: \"ada\", display_name: \"Ada\" },
      exclude: existing,
      authenticator_selection: { user_verification: \"preferred\", resident_key: \"preferred\" }
    )
  end

  def self.register(credential, challenge)
    webauthn_credential = WebAuthn::Credential.from_create(credential)
    webauthn_credential.verify(challenge)
    [webauthn_credential.id, webauthn_credential.public_key, webauthn_credential.sign_count]
  rescue WebAuthn::Error => e
    e.class.name
  end

  def self.sign_in_options(ids)
    WebAuthn::Credential.options_for_get(allow: ids, user_verification: \"preferred\")
  end

  def self.sign_in(credential, challenge, public_key, sign_count)
    webauthn_credential = WebAuthn::Credential.from_get(credential)
    webauthn_credential.verify(challenge, public_key: public_key, sign_count: sign_count)
    webauthn_credential.sign_count
  rescue WebAuthn::Error => e
    e.class.name
  end

  def self.registration_request(handle, existing)
    options = registration_options(handle, existing)
    [options.challenge, options.as_json]
  end

  def self.sign_in_request(ids)
    options = sign_in_options(ids)
    [options.challenge, options.as_json]
  end
end
";
