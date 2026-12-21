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
        // ROUNDHOUSE_KEEP_EMITTED keeps the tree to debug a failing probe, as the emit_and_run harness does.
        if std::env::var_os("ROUNDHOUSE_KEEP_EMITTED").is_some() {
            eprintln!("kept {}", self.0.display());
            return;
        }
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
    let ruby_svc = std::fs::read_to_string(out_ruby.join("app/models/saml_helper.rb")).unwrap();
    assert!(
        ruby_svc.contains("OpenSSL::PKey::RSA.new(pem, \"\")") && !ruby_svc.contains("OpenSSL::PKey.read"),
        "Ruby target must keep OpenSSL::PKey::RSA.new(pem, \"\") verbatim:\n{ruby_svc}"
    );

    // 3. Non-Ruby targets refuse `OneLogin::RubySaml::*`.
    let (ok_rust, err_rust, _) = app.emit("rust");
    assert!(!ok_rust, "rust target should refuse OneLogin::RubySaml:\n{err_rust}");

    // 4. Execute the emitted pure-Ruby SAML port & RSA signing end-to-end under Ruby
    //    with a freshly generated 2048-bit RSA keypair & X.509 self-signed certificate.
    let probe = r###"
# runtime/sqlite3_database.rb declares its authorizer FFI at load (Spinel's ffi_*); this CRuby probe runs only the SAML port
class Module
  def ffi_source(*) = nil
  def ffi_callback(*) = nil
  def ffi_func(*) = nil
end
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

# Test OpenSSL::PKey::RSA.new(pem) -> OpenSSL::PKey.read(pem) + non-RSA rejection
sig = SamlHelper.sign_jwt_payload(key.to_pem, "roundhouse-jwt")
raise "jwt verify failed" unless cert.public_key.verify(OpenSSL::Digest.new("SHA256"), sig, "roundhouse-jwt")
ec_key = OpenSSL::PKey::EC.generate("prime256v1")
ec_rejected = begin
  SamlHelper.sign_jwt_payload(ec_key.private_to_pem, "roundhouse-jwt")
  false
rescue OpenSSL::PKey::PKeyError
  true
end
raise "expected non-RSA EC key to be rejected" unless ec_rejected

# Test Authrequest#uuid / #request_id matches the AuthnRequest XML ID
req = OneLogin::RubySaml::Authrequest.new
raise "uuid/request_id mismatch" unless req.uuid && req.uuid == req.request_id && req.uuid.start_with?("_")
req_url = req.create(SamlHelper.settings(cert_pem), { "RelayState" => "/home" })
encoded_req = req_url[/SAMLRequest=([^&]+)/, 1]
raw_deflated = Base64.decode64(encoded_req.gsub(/%([0-9A-Fa-f]{2})/) { [$1.hex].pack("C") })
inflated_xml = Zlib::Inflate.new(-Zlib::MAX_WBITS).inflate(raw_deflated)
raise "AuthnRequest XML missing uuid #{req.uuid}: #{inflated_xml}" unless inflated_xml.include?(%Q(ID="#{req.uuid}"))

# Build a cryptographically signed SAMLResponse with configurable C14N, transforms, conditions, InResponseTo, and attributes
def sign_saml(
  key,
  cert_pem,
  nameid:,
  not_on_or_after:,
  audience:,
  include_conditions: true,
  include_audience_restriction: true,
  include_authn_statement: true,
  response_in_response_to: nil,
  scd_in_response_to: nil,
  response_extra_attrs: "",
  assertion_extra_attrs: "",
  transforms_xml: %Q(<ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/><ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/></ds:Transforms>),
  digest_exclusive: true,
  extra_attrs_xml: "",
  subject_confirmation_xml: nil,
  authn_extra_attrs: ""
)
  nb = (Time.now.utc - 60).strftime("%Y-%m-%dT%H:%M:%SZ")
  noa = not_on_or_after.utc.strftime("%Y-%m-%dT%H:%M:%SZ")
  assertion_id = "_assert_123"
  resp_irt_attr = response_in_response_to ? %Q( InResponseTo="#{response_in_response_to}") : ""
  scd_irt_attr = scd_in_response_to ? %Q( InResponseTo="#{scd_in_response_to}") : ""
  conditions_xml = if !include_conditions
    ""
  elsif include_audience_restriction
    %Q(<saml:Conditions NotBefore="#{nb}" NotOnOrAfter="#{noa}"><saml:AudienceRestriction><saml:Audience>#{audience}</saml:Audience></saml:AudienceRestriction></saml:Conditions>)
  else
    %Q(<saml:Conditions NotBefore="#{nb}" NotOnOrAfter="#{noa}"/>)
  end
  authn_xml = include_authn_statement ? %Q(<saml:AuthnStatement AuthnInstant="#{nb}"#{authn_extra_attrs}/>) : ""
  assertion_no_sig = %Q(<saml:Assertion xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="#{assertion_id}" IssueInstant="#{nb}" Version="2.0"#{assertion_extra_attrs}><saml:Issuer>https://idp.example.test</saml:Issuer><saml:Subject><saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress">#{nameid}</saml:NameID>#{subject_confirmation_xml || %Q(<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="#{noa}" Recipient="https://sp.example.test/saml/acs"#{scd_irt_attr}/></saml:SubjectConfirmation>)}</saml:Subject>#{conditions_xml}#{authn_xml}<saml:AttributeStatement><saml:Attribute Name="first_name"><saml:AttributeValue>Alice</saml:AttributeValue></saml:Attribute>#{extra_attrs_xml}</saml:AttributeStatement></saml:Assertion>)
  envelope_no_sig = %Q(<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp_1" Version="2.0" IssueInstant="#{nb}" Destination="https://sp.example.test/saml/acs"#{resp_irt_attr}#{response_extra_attrs}><saml:Issuer>https://idp.example.test</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>#{assertion_no_sig}</samlp:Response>)
  doc_for_digest = OneLogin::RubySaml::XmlParser.parse(envelope_no_sig)
  assertion_for_digest = doc_for_digest.child_elements("Assertion", "urn:oasis:names:tc:SAML:2.0:assertion")[0]
  c14n_assertion = OneLogin::RubySaml::C14n.canonicalize(assertion_for_digest, exclusive: digest_exclusive)
  digest_b64 = Base64.strict_encode64(OpenSSL::Digest.new("SHA256").digest(c14n_assertion))

  signed_info = %Q(<ds:SignedInfo xmlns:ds="http://www.w3.org/2000/09/xmldsig#"><ds:CanonicalizationMethod Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/><ds:SignatureMethod Algorithm="http://www.w3.org/2001/04/xmldsig-more#rsa-sha256"/><ds:Reference URI="##{assertion_id}">#{transforms_xml}<ds:DigestMethod Algorithm="http://www.w3.org/2001/04/xmlenc#sha256"/><ds:DigestValue>#{digest_b64}</ds:DigestValue></ds:Reference></ds:SignedInfo>)
  c14n_si = OneLogin::RubySaml::C14n.canonicalize(OneLogin::RubySaml::XmlParser.parse(signed_info), exclusive: true)
  sig_b64 = Base64.strict_encode64(key.sign(OpenSSL::Digest.new("SHA256"), c14n_si))
  sig_xml = %Q(<ds:Signature xmlns:ds="http://www.w3.org/2000/09/xmldsig#">#{signed_info}<ds:SignatureValue>#{sig_b64}</ds:SignatureValue></ds:Signature>)

  signed_assertion = assertion_no_sig.sub("<saml:Subject>", "#{sig_xml}<saml:Subject>")
  response_xml = %Q(<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="_resp_1" Version="2.0" IssueInstant="#{nb}" Destination="https://sp.example.test/saml/acs"#{resp_irt_attr}#{response_extra_attrs}><saml:Issuer>https://idp.example.test</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status>#{signed_assertion}</samlp:Response>)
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

# Missing Conditions or missing AudienceRestriction must be rejected when sp_entity_id is configured
no_cond_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://sp.example.test/saml/metadata", include_conditions: false)
res_no_cond = SamlHelper.verify_response(no_cond_b64, cert_pem)
raise "missing Conditions accepted: #{res_no_cond}" unless res_no_cond.start_with?("ERR:")

no_aud_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://sp.example.test/saml/metadata", include_audience_restriction: false)
res_no_aud = SamlHelper.verify_response(no_aud_b64, cert_pem)
raise "missing AudienceRestriction accepted: #{res_no_aud}" unless res_no_aud.start_with?("ERR:")

# Missing AuthnStatement must be rejected
no_authn_b64 = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://sp.example.test/saml/metadata", include_authn_statement: false)
res_no_authn = SamlHelper.verify_response(no_authn_b64, cert_pem)
raise "missing AuthnStatement accepted: #{res_no_authn}" unless res_no_authn.start_with?("ERR:")

# Inclusive C14N 1.0 carries inherited xml:* attributes onto the canonicalized subtree root (with local override),
# while Exclusive C14N does not inherit them.
xml_doc = OneLogin::RubySaml::XmlParser.parse(%Q(<r xmlns:a="urn:a" xml:lang="en" xml:space="preserve"><c xml:lang="fr"><d/></c></r>))
c_node = xml_doc.child_elements("c")[0]
d_node = c_node.child_elements("d")[0]
raise "ns_scope should be shared when child declares no namespaces" unless c_node.ns_scope.equal?(xml_doc.ns_scope) && d_node.ns_scope.equal?(xml_doc.ns_scope)
inc_c14n = OneLogin::RubySaml::C14n.canonicalize(c_node, exclusive: false)
raise "inclusive C14N missing inherited xml:space or local xml:lang: #{inc_c14n}" unless inc_c14n == %Q(<c xmlns:a="urn:a" xml:lang="fr" xml:space="preserve"><d></d></c>)
exc_c14n = OneLogin::RubySaml::C14n.canonicalize(c_node, exclusive: true)
raise "exclusive C14N must not inherit xml:space: #{exc_c14n}" unless exc_c14n == %Q(<c xml:lang="fr"><d></d></c>)

# End-to-end signed assertion with inclusive C14N 1.0 + inherited xml:lang on Response
inc_signed_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  response_extra_attrs: %Q( xml:lang="en" xmlns:extra="https://extra.example"),
  transforms_xml: %Q(<ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/><ds:Transform Algorithm="http://www.w3.org/TR/2001/REC-xml-c14n-20010315"/></ds:Transforms>),
  digest_exclusive: false
)
res_inc = SamlHelper.verify_response(inc_signed_b64, cert_pem)
raise "inclusive C14N signed response failed: #{res_inc}" unless res_inc == "alice@example.test|Alice"

# Reference transform chain: enveloped-signature ONLY defaults to Inclusive C14N 1.0
env_only_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  response_extra_attrs: %Q( xmlns:extra="https://extra.example"),
  transforms_xml: %Q(<ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/></ds:Transforms>),
  digest_exclusive: false
)
res_env_only = SamlHelper.verify_response(env_only_b64, cert_pem)
raise "enveloped-only (implicit inclusive C14N) failed: #{res_env_only}" unless res_env_only == "alice@example.test|Alice"

# Missing enveloped-signature transform must NOT silently strip the signature
no_env_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  transforms_xml: %Q(<ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/></ds:Transforms>),
  digest_exclusive: true
)
res_no_env = SamlHelper.verify_response(no_env_b64, cert_pem)
raise "missing enveloped-signature transform accepted: #{res_no_env}" unless res_no_env.start_with?("ERR:")

# Invalid transform order (enveloped-signature after C14N) must be rejected
bad_order_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  transforms_xml: %Q(<ds:Transforms><ds:Transform Algorithm="http://www.w3.org/2001/10/xml-exc-c14n#"/><ds:Transform Algorithm="http://www.w3.org/2000/09/xmldsig#enveloped-signature"/></ds:Transforms>),
  digest_exclusive: true
)
res_bad_order = SamlHelper.verify_response(bad_order_b64, cert_pem)
raise "out-of-order transforms accepted: #{res_bad_order}" unless res_bad_order.start_with?("ERR:")

# InResponseTo binding (matches_request_id)
bound_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  response_in_response_to: req.uuid,
  scd_in_response_to: req.uuid
)
r_ok = OneLogin::RubySaml::Response.new(bound_b64, settings: SamlHelper.settings(cert_pem), matches_request_id: req.uuid)
raise "matching InResponseTo failed: #{r_ok.errors}" unless r_ok.is_valid? && r_ok.in_response_to == req.uuid

r_wrong = OneLogin::RubySaml::Response.new(bound_b64, settings: SamlHelper.settings(cert_pem), matches_request_id: "_other_req")
raise "mismatched InResponseTo accepted" if r_wrong.is_valid?

r_missing_irt = OneLogin::RubySaml::Response.new(good_b64, settings: SamlHelper.settings(cert_pem), matches_request_id: req.uuid)
raise "missing InResponseTo accepted when matches_request_id set" if r_missing_irt.is_valid?

bad_scd_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  response_in_response_to: req.uuid,
  scd_in_response_to: "_wrong_scd_id"
)
r_bad_scd = OneLogin::RubySaml::Response.new(bad_scd_b64, settings: SamlHelper.settings(cert_pem), matches_request_id: req.uuid)
raise "mismatched SubjectConfirmationData InResponseTo accepted" if r_bad_scd.is_valid?

# ruby-saml 1.18.1 requires a bearer SubjectConfirmation with SubjectConfirmationData, with or without matches_request_id
[["", "no SubjectConfirmation"],
 [%Q(<saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"/>), "a SubjectConfirmation without data"]].each do |sc_xml, what|
  b64 = sign_saml(
    key, cert_pem,
    nameid: "alice@example.test",
    not_on_or_after: Time.now + 300,
    audience: "https://sp.example.test/saml/metadata",
    subject_confirmation_xml: sc_xml
  )
  r = OneLogin::RubySaml::Response.new(b64, settings: SamlHelper.settings(cert_pem))
  raise "#{what} accepted" if r.is_valid?
  raise "#{what}: #{r.errors.inspect}" unless r.errors.any? { |e| e.include?("A valid SubjectConfirmation was not found") }
end

# AttributeValue: xsi:nil (by namespace URI), ordinary empty string, and qualified/unqualified nested NameID
special_attrs = %Q(<saml:Attribute Name="nil_true"><saml:AttributeValue xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:nil="true"/></saml:Attribute><saml:Attribute Name="nil_one"><saml:AttributeValue xmlns:nsx="http://www.w3.org/2001/XMLSchema-instance" nsx:nil="1"/></saml:Attribute><saml:Attribute Name="empty_str"><saml:AttributeValue/></saml:Attribute><saml:Attribute Name="fake_nil"><saml:AttributeValue xmlns:xsi="https://not-xsi.example" xsi:nil="true"/></saml:Attribute><saml:Attribute Name="targeted_id"><saml:AttributeValue><saml:NameID NameQualifier="https://idp.example.test">123</saml:NameID></saml:AttributeValue></saml:Attribute><saml:Attribute Name="plain_nid"><saml:AttributeValue><saml:NameID>456</saml:NameID></saml:AttributeValue></saml:Attribute>)
attrs_b64 = sign_saml(
  key, cert_pem,
  nameid: "alice@example.test",
  not_on_or_after: Time.now + 300,
  audience: "https://sp.example.test/saml/metadata",
  extra_attrs_xml: special_attrs
)
r_attrs = OneLogin::RubySaml::Response.new(attrs_b64, settings: SamlHelper.settings(cert_pem))
raise "special attrs response invalid: #{r_attrs.errors}" unless r_attrs.is_valid?
raise "xsi:nil=true should be nil" unless r_attrs.attributes.include?("nil_true") && r_attrs.attributes.single("nil_true").nil? && r_attrs.attributes.multi("nil_true") == [nil]
raise "nsx:nil=1 should be nil" unless r_attrs.attributes.single("nil_one").nil? && r_attrs.attributes.multi("nil_one") == [nil]
raise "empty AttributeValue should be ''" unless r_attrs.attributes.single("empty_str") == ""
raise "non-XSI nil attr should remain ''" unless r_attrs.attributes.single("fake_nil") == ""
raise "qualified NameID mismatch: #{r_attrs.attributes.single('targeted_id').inspect}" unless r_attrs.attributes.single("targeted_id") == "https://idp.example.test/123"
raise "unqualified NameID mismatch: #{r_attrs.attributes.single('plain_nid').inspect}" unless r_attrs.attributes.single("plain_nid") == "456"

# XML parser bounds: nesting depth, namespace declaration count, and document size
deep_xml = ("<a>" * 70) + ("</a>" * 70)
r_deep = OneLogin::RubySaml::Response.new(Base64.strict_encode64(deep_xml), settings: SamlHelper.settings(cert_pem))
raise "deeply nested XML accepted" if r_deep.is_valid?
raise "unexpected deep error: #{r_deep.errors}" unless r_deep.errors.any? { |e| e.include?("nesting depth") }

many_ns = (0..130).map { |i| %Q(xmlns:p#{i}="urn:p#{i}") }.join(" ")
ns_xml = "<r #{many_ns}/>"
r_ns = OneLogin::RubySaml::Response.new(Base64.strict_encode64(ns_xml), settings: SamlHelper.settings(cert_pem))
raise "excessive namespaces accepted" if r_ns.is_valid?
raise "unexpected ns error: #{r_ns.errors}" unless r_ns.errors.any? { |e| e.include?("namespace") }

big_xml = "<r>" + ("x" * (1_048_576 + 16)) + "</r>"
r_big = OneLogin::RubySaml::Response.new(Base64.strict_encode64(big_xml), settings: SamlHelper.settings(cert_pem))
raise "oversized XML accepted" if r_big.is_valid?
raise "unexpected size error: #{r_big.errors}" unless r_big.errors.any? { |e| e.include?("maximum size") }

# Only idp_cert_fingerprint set: the certificate the signature carries is trusted when its digest matches.
cert_body = cert_pem.lines.reject { |l| l.start_with?("-----") }.join.delete("\n")
keyed_xml = Base64.strict_decode64(good_b64).sub("</ds:SignatureValue>", "</ds:SignatureValue><ds:KeyInfo><ds:X509Data><ds:X509Certificate>#{cert_body}</ds:X509Certificate></ds:X509Data></ds:KeyInfo>")
fp_check = lambda do |fingerprint, algorithm = nil|
  settings = SamlHelper.settings(nil)
  settings.idp_cert_fingerprint = fingerprint
  settings.idp_cert_fingerprint_algorithm = algorithm if algorithm
  resp = OneLogin::RubySaml::Response.new(Base64.strict_encode64(keyed_xml), settings: settings, allowed_clock_drift: 30)
  resp.is_valid? ? resp.nameid : "ERR:#{resp.errors.join(';')}"
end
sha1_fp = OpenSSL::Digest::SHA1.hexdigest(cert.to_der).upcase.scan(/../).join(":")
raise "fingerprint-only rejected: #{fp_check.call(sha1_fp)}" unless fp_check.call(sha1_fp) == "alice@example.test"
sha256_fp = OpenSSL::Digest::SHA256.hexdigest(cert.to_der)
raise "sha256 fingerprint rejected" unless fp_check.call(sha256_fp, "http://www.w3.org/2001/04/xmlenc#sha256") == "alice@example.test"
sha512_fp = OpenSSL::Digest::SHA512.hexdigest(cert.to_der)
raise "sha512 fingerprint rejected" unless fp_check.call(sha512_fp, "http://www.w3.org/2001/04/xmlenc#sha512") == "alice@example.test"
raise "wrong fingerprint accepted" unless fp_check.call("00" * 20).start_with?("ERR:")

# An unmatched `&` scans at most an entity's length, and multibyte text keeps its byte offsets.
raise "unescape zero-padded" unless OneLogin::RubySaml::XmlUtil.unescape("&#0000000000065;&#x000041;") == "AA"
raise "unescape multibyte" unless OneLogin::RubySaml::XmlUtil.unescape("\u00e9&amp;\u00e9").b == "\u00e9&\u00e9".b
# Exclusive C14N re-emits an inherited namespace per sibling; its output is bounded before the signature is checked.
wide = %Q(<r xmlns:a="urn:x:#{"y" * 10_000}">) + "<a:x/>" * 1000 + "</r>"
begin
  OneLogin::RubySaml::C14n.canonicalize(OneLogin::RubySaml::XmlParser.parse(wide), exclusive: true)
  raise "c14n output was not bounded"
rescue OneLogin::RubySaml::ValidationError => e
  raise "unexpected c14n error: #{e.message}" unless e.message.include?("Canonicalized XML exceeds maximum size")
end

# ruby-saml 1.18.1 parity (review threads left from #2797).
u = OneLogin::RubySaml::XmlUtil
raise "fraction dropped" unless u.parse_iso8601_utc("2026-02-28T12:00:00.500Z") - u.parse_iso8601_utc("2026-02-28T12:00:00Z") == 0.5
raise "Feb 30 accepted" unless u.parse_iso8601_utc("2026-02-30T00:00:00Z").nil?
["&#xzz;", "&#0;", "&#x110000;", "&#-1;", "&#x-41;"].each do |bad|
  begin
    u.unescape(bad)
    raise "invalid reference #{bad} accepted"
  rescue OneLogin::RubySaml::ValidationError
  end
end
raise "attribute not normalized" unless OneLogin::RubySaml::XmlParser.parse(%Q(<r a="x\ty\r\nz&#xA;w"/>)).attr("a") == "x y z\nw"
check = lambda do |b64, settings = SamlHelper.settings(cert_pem)|
  resp = OneLogin::RubySaml::Response.new(b64, settings: settings, allowed_clock_drift: 30)
  resp.is_valid? ? resp.nameid : "ERR:#{resp.errors.join(';')}"
end
noa_soon = sign_saml(key, cert_pem, nameid: "alice@example.test", not_on_or_after: Time.now + 300, audience: "https://sp.example.test/saml/metadata",
                     authn_extra_attrs: %Q( SessionNotOnOrAfter="#{(Time.now.utc - 120).strftime("%Y-%m-%dT%H:%M:%SZ")}"))
raise "past SessionNotOnOrAfter accepted" unless check.call(noa_soon).include?("SessionNotOnOrAfter")
empty_dest = Base64.strict_encode64(Base64.strict_decode64(good_b64).sub(%Q(Destination="https://sp.example.test/saml/acs"), %Q(Destination="")))
raise "empty Destination accepted" unless check.call(empty_dest).include?("empty Destination")
hard = SamlHelper.settings(cert_pem)
hard.soft = false
begin
  OneLogin::RubySaml::Response.new(empty_dest, settings: hard).is_valid?
  raise "soft = false did not raise"
rescue OneLogin::RubySaml::ValidationError => e
  raise "unexpected soft = false error: #{e.message}" unless e.message.include?("empty Destination")
end
reused = OneLogin::RubySaml::Response.new(good_b64, settings: SamlHelper.settings(cert_pem), allowed_clock_drift: 30)
raise "reused response invalid" unless reused.is_valid?
raise "a second is_valid? lost the nameid" unless reused.is_valid? && reused.nameid == "alice@example.test"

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

#[test]
fn test_only_ruby_saml_emits_gemfile_entry_and_rust_refuses_attributes() {
    let app = App(scratch::dir("roundhouse-ruby-saml-test-only"));
    app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\nend\n");
    app.write(
        "config/routes.rb",
        "Rails.application.routes.draw do\n  get \"/ok\", to: \"home#index\"\nend\n",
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
        "app/controllers/home_controller.rb",
        "class HomeController < ApplicationController\n  def index\n    render plain: \"ok\"\n  end\nend\n",
    );
    app.write(
        "test/models/saml_only_test.rb",
        "class SamlOnlyTest < ActiveSupport::TestCase\n  def test_attrs\n    a = OneLogin::RubySaml::Attributes.new({ \"k\" => [\"v\"] })\n    assert_equal \"v\", a.single(\"k\")\n  end\nend\n",
    );

    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    let gemfile = std::fs::read_to_string(out_ruby.join("Gemfile")).unwrap();
    assert!(
        gemfile.contains("gem \"ruby-saml\""),
        "test-only OneLogin::RubySaml reference must add ruby-saml to Gemfile:\n{gemfile}"
    );

    // Direct OneLogin::RubySaml::Attributes reference in app code must be refused on Rust.
    app.write(
        "app/services/attrs_only.rb",
        "class AttrsOnly\n  def self.make\n    OneLogin::RubySaml::Attributes.new({})\n  end\nend\n",
    );
    let (ok_rust, err_rust, _) = app.emit("rust");
    assert!(
        !ok_rust,
        "rust target must refuse OneLogin::RubySaml::Attributes:\n{err_rust}"
    );
}

#[test]
fn rsa_new_preserved_in_expression_round_trip() {
    let parse_and_emit = |src: &str| -> String {
        let parsed = ruby_prism::parse(src.as_bytes());
        assert!(parsed.errors().next().is_none(), "parse failed for {src}");
        let program = parsed.node().as_program_node().unwrap();
        let stmt = program.statements().body().iter().next().unwrap();
        let expr = roundhouse::ingest::ingest_expr(&stmt, "<round-trip>").unwrap();
        roundhouse::emit::ruby::emit_expr(&expr)
    };
    assert_eq!(
        parse_and_emit(r#"OpenSSL::PKey::RSA.new("pem")"#),
        r#"OpenSSL::PKey::RSA.new("pem")"#
    );
    assert_eq!(
        parse_and_emit(r#"OpenSSL::PKey::RSA.new("pem", "")"#),
        r#"OpenSSL::PKey::RSA.new("pem", "")"#
    );
}
