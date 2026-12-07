//! End-to-end tests for modeled `ruby-saml` (`OneLogin::RubySaml::*`),
//! `SQLite3::Database#prepare` / `SQLite3::Statement`, and
//! `OpenSSL::PKey::RSA.new(pem)` lowering on Spinel and Ruby targets.
#[path = "support/scratch.rs"]
mod scratch;

use std::path::PathBuf;
use std::process::Command;

struct App(PathBuf);

impl App {
    fn new() -> Self {
        let app = Self(scratch::dir("roundhouse-ruby-saml"));
        app.write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define do\nend\n",
        );
        app.write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/saml/metadata\", to: \"sso#metadata\"\n  post \"/saml/acs\", to: \"sso#acs\"\n  get \"/sql\", to: \"sso#sql\"\n  get \"/jwt\", to: \"sso#jwt\"\nend\n",
        );
        app.write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        );
        app.write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        );
        app.write(
            "app/services/saml_helper.rb",
            r##"class SamlHelper
  def self.settings(cert_pem)
    OneLogin::RubySaml::Settings.new.tap do |s|
      s.idp_sso_service_url = "https://idp.example.test/sso"
      s.idp_cert = cert_pem
      s.sp_entity_id = "https://sp.example.test/saml/metadata"
      s.assertion_consumer_service_url = "https://sp.example.test/saml/acs"
      s.name_identifier_format = "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress"
    end
  end

  def self.login_url(cert_pem)
    OneLogin::RubySaml::Authrequest.new.create(settings(cert_pem), { "RelayState" => "/home" })
  end

  def self.metadata_xml(cert_pem)
    OneLogin::RubySaml::Metadata.new.generate(settings(cert_pem))
  end

  def self.verify_response(raw_b64, cert_pem)
    resp = OneLogin::RubySaml::Response.new(raw_b64, settings: settings(cert_pem), allowed_clock_drift: 30)
    return "ERR:#{resp.errors.join(';')}" unless resp.is_valid?
    first = resp.attributes.single("first_name")
    first ? "#{resp.nameid}|#{first}" : resp.nameid
  end

  def self.sign_jwt_payload(pem, data)
    key = OpenSSL::PKey::RSA.new(pem, "")
    key.sign(OpenSSL::Digest.new("SHA256"), data)
  end

  def self.query_stmt(path, sql, params)
    db = SQLite3::Database.new(path)
    begin
      stmt = db.prepare(sql)
      begin
        stmt.bind_params(*params)
        cols = stmt.columns
        rows = []
        stmt.each do |row|
          rows << cols.zip(row).to_h
        end
        { rows: rows, changes: db.changes, last_id: db.last_insert_row_id }
      ensure
        stmt.close
      end
    ensure
      db.close
    end
  end
end
"##,
        );
        app.write(
            "app/controllers/sso_controller.rb",
            r##"class SsoController < ApplicationController
  def metadata
    render xml: SamlHelper.metadata_xml("")
  end

  def acs
    render plain: SamlHelper.verify_response(params[:SAMLResponse].to_s, "").to_s
  end

  def sql
    render plain: SamlHelper.query_stmt(":memory:", "SELECT 1 AS ok", []).to_s
  end

  def jwt
    render plain: SamlHelper.sign_jwt_payload("", "hi").bytesize.to_s
  end
end
"##,
        );
        app
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    fn emit(&self, target: &str) -> (bool, String, PathBuf) {
        let out = self.0.join("out").join(target);
        let _ = std::fs::remove_dir_all(&out);
        let output = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", target])
            .arg(&self.0)
            .arg("-o")
            .arg(&out)
            .output()
            .expect("run roundhouse");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            out,
        )
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ruby_saml_sqlite_stmt_and_rsa_pem_emit_and_run() {
    let app = App::new();

    // 1. Spinel emits the pure-Ruby SAML port, SQLite3::Statement, and OpenSSL::PKey.read lowering.
    let (ok_spinel, err_spinel, out_spinel) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");

    let saml_port = std::fs::read_to_string(out_spinel.join("runtime/ruby_saml.rb")).unwrap();
    assert!(saml_port.contains("class Response"), "{saml_port}");

    let sqlite_port = std::fs::read_to_string(out_spinel.join("runtime/sqlite3_database.rb")).unwrap();
    assert!(sqlite_port.contains("class Statement"), "{sqlite_port}");
    assert!(sqlite_port.contains("def last_insert_row_id"), "{sqlite_port}");

    let svc = std::fs::read_to_string(out_spinel.join("app/models/saml_helper.rb")).unwrap();
    assert!(svc.contains("require_relative \"../../runtime/ruby_saml\""), "{svc}");
    assert!(svc.contains("require_relative \"../../runtime/sqlite3_database\""), "{svc}");
    assert!(
        svc.contains("OpenSSL::PKey.read(pem)"),
        "expected OpenSSL::PKey::RSA.new(pem) to lower to OpenSSL::PKey.read(pem):\n{svc}"
    );

    // 2. Ruby target swaps `runtime/ruby_saml.rb` to `require "onelogin/ruby-saml"` and pins `ruby-saml` in Gemfile.
    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    let ruby_shim = std::fs::read_to_string(out_ruby.join("runtime/ruby_saml.rb")).unwrap();
    assert!(ruby_shim.contains("require \"onelogin/ruby-saml\""), "{ruby_shim}");
    let gemfile = std::fs::read_to_string(out_ruby.join("Gemfile")).unwrap();
    assert!(gemfile.contains("gem \"ruby-saml\""), "{gemfile}");

    // 3. Non-Ruby targets refuse `OneLogin::RubySaml::*`.
    let (ok_rust, err_rust, _) = app.emit("rust");
    assert!(!ok_rust, "rust target should refuse OneLogin::RubySaml:\n{err_rust}");

    // 4. Execute the emitted pure-Ruby SAML port & RSA signing end-to-end under Ruby
    //    with a freshly generated 2048-bit RSA keypair & X.509 self-signed certificate.
    let probe = r###"
require "openssl"
require "base64"
require "time"
require_relative "runtime/ruby_saml"
require_relative "app/models/saml_helper"

# Generate an IdP RSA key & self-signed X.509 cert
key = OpenSSL::PKey::RSA.generate(2048)
cert = OpenSSL::X509::Certificate.new
cert.version = 2
cert.serial = 1
cert.subject = OpenSSL::X509::Name.parse("/CN=idp.example.test")
cert.issuer = cert.subject
cert.public_key = key.public_key
cert.not_before = Time.now - 60
cert.not_after = Time.now + 3600
cert.sign(key, OpenSSL::Digest.new("SHA256"))
cert_pem = cert.to_pem

# Test Authrequest & Metadata
url = SamlHelper.login_url(cert_pem)
raise "bad login url: #{url}" unless url.start_with?("https://idp.example.test/sso?SAMLRequest=") && url.include?("RelayState=%2Fhome")
meta = SamlHelper.metadata_xml(cert_pem)
raise "bad metadata" unless meta.include?("https://sp.example.test/saml/acs")

# Test OpenSSL::PKey::RSA.new(pem) -> OpenSSL::PKey.read(pem)
sig = SamlHelper.sign_jwt_payload(key.to_pem, "roundhouse-jwt")
raise "jwt verify failed" unless cert.public_key.verify(OpenSSL::Digest.new("SHA256"), sig, "roundhouse-jwt")

# Build a cryptographically signed SAMLResponse with Exclusive C14N + RSA-SHA256
def sign_saml(key, cert_pem, nameid:, not_on_or_after:, audience:)
  nb = (Time.now.utc - 60).strftime("%Y-%m-%dT%H:%M:%SZ")
  noa = not_on_or_after.utc.strftime("%Y-%m-%dT%H:%M:%SZ")
  assertion_id = "_assert_123"
  assertion_no_sig = %Q(<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="#{assertion_id}" IssueInstant="#{nb}" Version="2.0"><saml:Issuer>https://idp.example.test</saml:Issuer><saml:Subject><saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">#{nameid}</saml:NameID><saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="#{noa}" Recipient="https://sp.example.test/saml/acs"/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore="#{nb}" NotOnOrAfter="#{noa}"><saml:AudienceRestriction><saml:Audience>#{audience}</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AuthnStatement AuthnInstant="#{nb}"/><saml:AttributeStatement><saml:Attribute Name="first_name"><saml:AttributeValue>Alice</saml:AttributeValue></saml:Attribute></saml:AttributeStatement></saml:Assertion>)
  doc_for_digest = OneLogin::RubySaml::XmlParser.parse(assertion_no_sig)
  c14n_assertion = OneLogin::RubySaml::C14n.canonicalize(doc_for_digest, exclusive: true)
  digest_b64 = Base64.strict_encode64(OpenSSL::Digest.new("SHA256").digest(c14n_assertion))

  signed_info = %Q(<ds:SignedInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#"><ds:CanonicalizationMethod Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/><ds:SignatureMethod Algorithm="http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"/><ds:Reference URI="##{assertion_id}"><ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/><ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/></ds:Transforms><ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/><ds:DigestValue>#{digest_b64}</ds:DigestValue></ds:Reference></ds:SignedInfo>)
  c14n_si = OneLogin::RubySaml::C14n.canonicalize(OneLogin::RubySaml::XmlParser.parse(signed_info), exclusive: true)
  sig_b64 = Base64.strict_encode64(key.sign(OpenSSL::Digest.new("SHA256"), c14n_si))
  sig_xml = %Q(<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#">#{signed_info}<ds:SignatureValue>#{sig_b64}</ds:SignatureValue></ds:Signature>)

  signed_assertion = assertion_no_sig.sub("<saml:Subject>", "#{sig_xml}<saml:Subject>")
  response_xml = %Q(<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp_1" Version="2.0" IssueInstant="#{nb}" Destination="https://sp.example.test/saml/acs"><saml:Issuer>https://idp.example.test</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>#{signed_assertion}</samlp:Response>)
  Base64.strict_encode64(response_xml)
end

good_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://sp.example.test/saml/metadata")
res_good = SamlHelper.verify_response(good_b64, cert_pem)
raise "expected alice@example.test|Alice, got #{res_good}" unless res_good == "alice@example.test|Alice"

# Tampered NameID must be rejected
tampered_xml = Base64.strict_decode64(good_b64).sub("alice@example.test", "evil@example.test")
res_tampered = SamlHelper.verify_response(Base64.strict_encode64(tampered_xml), cert_pem)
raise "tampered response accepted: #{res_tampered}" unless res_tampered.start_with?("ERR:")

# Expired assertion must be rejected
expired_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now - 120, audience: "https://sp.example.test/saml/metadata")
res_expired = SamlHelper.verify_response(expired_b64, cert_pem)
raise "expired response accepted: #{res_expired}" unless res_expired.start_with?("ERR:")

# Wrong audience must be rejected
wrong_aud_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://other.example.test")
res_aud = SamlHelper.verify_response(wrong_aud_b64, cert_pem)
raise "wrong audience accepted: #{res_aud}" unless res_aud.start_with?("ERR:")

puts "RUBY_SAML_COMPAT_OK"
"###;
    std::fs::write(out_spinel.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_spinel.join("_probe.rb"))
        .current_dir(&out_spinel)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("RUBY_SAML_COMPAT_OK"),
        "ruby probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
