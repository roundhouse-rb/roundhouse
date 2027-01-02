class RotpForms
  def show(label)
    v = begin
      yield
    rescue StandardError => e
      "#{e.class} #{e.message}"
    end
    puts "#{label}: #{v.inspect}"
  end

  def run
    key = "JBSWY3DPEHPK3PXP"
    t = Time.at(1_700_000_000)
    totp = ROTP::TOTP.new(key, issuer: "My: App")
    show("at") { totp.at(t) }
    show("at int") { totp.at(1_700_000_030) }
    show("interval") { totp.interval }
    show("secret") { totp.secret }
    show("digits") { [totp.digits, totp.digest, totp.name, totp.issuer] }
    show("uri") { totp.provisioning_uri("a b@example.com") }
    show("uri none") { totp.provisioning_uri }
    show("verify") { totp.verify(totp.at(t), at: t) }
    show("verify wrong") { totp.verify("000000", at: t) }
    show("verify empty") { totp.verify("", at: t) }
    show("verify late") { totp.verify(totp.at(t - 30), at: t) }
    show("verify behind") { totp.verify(totp.at(t - 30), at: t, drift_behind: 30) }
    show("verify ahead") { totp.verify(totp.at(t + 30), at: t, drift_ahead: 30) }
    show("verify after") { totp.verify(totp.at(t), at: t, after: t) }
    show("verify after old") { totp.verify(totp.at(t), at: t, after: t - 60) }
    show("verify int") { totp.verify(123_456, at: t) }
    show("now") { totp.verify(totp.now).is_a?(Integer) }
    show("digits 8") { ROTP::TOTP.new(key, digits: 8).at(t) }
    show("sha256") { ROTP::TOTP.new(key, digest: "sha256").at(t) }
    show("sha512") { ROTP::TOTP.new(key, digest: "sha512", interval: 60).at(t) }
    show("uri full") { ROTP::TOTP.new(key, digest: "sha256", digits: 8, interval: 60, issuer: "X").provisioning_uri("me") }
    show("uri params") { ROTP::TOTP.new(key, provisioning_params: { image: "https://e.com/a b.png" }).provisioning_uri("me") }
    show("uri no skip") { ROTP::TOTP.new(key, skip_default_uri_params: false).provisioning_uri("me") }
    show("uri name") { ROTP::TOTP.new(key, name: "n@e.com").provisioning_uri }
    hotp = ROTP::HOTP.new(key)
    show("hotp") { [hotp.at(0), hotp.at(1), hotp.at(1401)] }
    show("hotp verify") { hotp.verify(hotp.at(5), 5) }
    show("hotp wrong") { hotp.verify(hotp.at(5), 6) }
    show("hotp retries") { hotp.verify(hotp.at(5), 3, retries: 3) }
    show("hotp uri") { hotp.provisioning_uri("me", 2) }
    show("hotp neg") { hotp.at(-1) }
    show("b32 decode") { ROTP::Base32.decode(key).bytes }
    show("b32 lower") { ROTP::Base32.decode("jbswy3dp====").bytes }
    show("b32 bad") { ROTP::Base32.decode("1!") }
    show("b32 encode") { ROTP::Base32.encode("Hello!\xFF".b) }
    show("b32 random") { [ROTP::Base32.random.length, ROTP::Base32.random(32).length, ROTP::Base32.random_base32.length, ROTP::Base32.random_base32(16).length] }
    show("b32 round") { ROTP::Base32.decode(ROTP::Base32.encode("abcdefghij")) }
  end
end
