//! End-to-end tests for `encrypts :attr` and `ActiveRecord::Encryption`:
//!   - check + emit (`--target ruby` and `--target spinel`)
//!   - runtime wire-compatibility against real Rails 8.1 AES-256-GCM ciphertexts
//!     (non-deterministic, deterministic, empty string, Zlib >140B compression,
//!     key rotation, downcase, `where` on deterministic columns, validations
//!     reading decrypted plaintext, `support_unencrypted_data`, bad auth tag)
//!   - refusal on non-Ruby targets (`--target rust`) and on unmodeled options
#[path = "support/scratch.rs"]
mod scratch;

use std::path::PathBuf;
use std::process::Command;

struct App(PathBuf);

impl App {
    fn new() -> Self {
        let app = Self(scratch::dir("roundhouse-ar-encryption"));
        app.write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define do
  create_table :credentials do |t|
    t.string :slug, null: false
    t.string :token
    t.string :email
    t.string :notes
  end
end
"#,
        );
        app.write("config/routes.rb", "Rails.application.routes.draw do\nend\n");
        app.write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        );
        app.write(
            "config/initializers/active_record_encryption.rb",
            r#"generator = ActiveSupport::KeyGenerator.new(
  Rails.application.secret_key_base,
  hash_digest_class: OpenSSL::Digest::SHA256
)

ActiveRecord::Encryption.configure(
  primary_key: generator.generate_key("app active record encryption primary key", 32),
  deterministic_key: generator.generate_key("app active record encryption deterministic key", 32),
  key_derivation_salt: generator.generate_key("app active record encryption key derivation salt", 32)
)
"#,
        );
        app.write(
            "app/models/credential.rb",
            r#"class Credential < ApplicationRecord
  encrypts :token
  encrypts :email, deterministic: true, downcase: true
  encrypts :notes, support_unencrypted_data: true

  validates :slug, presence: true
  validates :token, length: { minimum: 4 }, allow_nil: true
end
"#,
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
fn ruby_and_spinel_emit_cleanly_and_run_rails_8_1_wire_compatible_encryption() {
    let app = App::new();

    // Spinel emits cleanly with RBS sidecar and runtime require.
    let (ok_spinel, err_spinel, out_spinel) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");
    assert!(out_spinel.join("runtime/active_record_encryption.rb").exists());
    assert!(out_spinel.join("runtime/active_record_encryption.rbs").exists());
    let spinel_boot = std::fs::read_to_string(out_spinel.join("boot.rb")).unwrap();
    assert!(spinel_boot.contains("require_relative \"runtime/active_record_encryption\""), "{spinel_boot}");
    let spinel_inits = std::fs::read_to_string(out_spinel.join("config/initializers.rb")).unwrap();
    assert!(spinel_inits.contains("ActiveRecord::Encryption.configure"), "{spinel_inits}");

    // Ruby emits cleanly and executes end-to-end against real Rails 8.1 vectors.
    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    assert!(out_ruby.join("runtime/active_record_encryption.rb").exists());

    let probe = r#"
require_relative "boot"

# Ensure the initializer configured encryption keys at boot.
raise "missing primary_key" if ActiveRecord::Encryption.config.primary_key.nil?
raise "missing salt" if ActiveRecord::Encryption.config.key_derivation_salt.nil?

# 1. Verify exact wire-compatibility against real Rails 8.1 ciphertexts.
ActiveRecord::Encryption.configure(
  primary_key: "primary-test-secret-0123456789ab",
  deterministic_key: "determ-test-secret-0123456789abc",
  key_derivation_salt: "salt-test-value-0123456789abcdef"
)

v_short_nd = '{"p":"/pWnBq4Mml+gRcY=","h":{"iv":"fZB6qw6hfNPwUbp2","at":"oq7faBzakeojsD0ESNHgig=="}}'
v_empty_nd = '{"p":"","h":{"iv":"Xaxcf4ziEpNzst71","at":"dnq4R/EEfOraBSiMOK5H0Q=="}}'
v_long_nd  = '{"p":"tJ74pVbGVNWmX+n6","h":{"iv":"FYNdYoiOHOK5n77N","at":"01fPS/p9dybLUtAklOFO2A==","c":true}}'
v_short_det = '{"p":"QBJbhOwv7h1P/CxJtRDmS+8G","h":{"iv":"5OyBbTmMNxMK11M4","at":"rajIu6NSLN/KTbhtmeMfIw=="}}'
v_long_det  = '{"p":"7Au2X7AjSv5I8vJq","h":{"iv":"uNxvjGLg9y/WwKX0","at":"SsPtpm1CPnlnveU9oYHjPQ==","c":true}}'

raise "short_nd mismatch" unless ActiveRecord::Encryption.decrypt_column(v_short_nd, false, false) == "hello-token"
raise "empty_nd mismatch" unless ActiveRecord::Encryption.decrypt_column(v_empty_nd, false, false) == ""
raise "long_nd mismatch" unless ActiveRecord::Encryption.decrypt_column(v_long_nd, false, false) == ("A" * 200)
raise "short_det decrypt mismatch" unless ActiveRecord::Encryption.decrypt_column(v_short_det, true, false) == "secret@example.com"
raise "long_det decrypt mismatch" unless ActiveRecord::Encryption.decrypt_column(v_long_det, true, false) == ("A" * 200)

# Deterministic encrypt must match Rails 8.1 byte-for-byte!
got_short_det = ActiveRecord::Encryption.encrypt_column("SECRET@example.com", true, true, true, -1)
raise "short_det encrypt mismatch: #{got_short_det}" unless got_short_det == v_short_det
got_long_det = ActiveRecord::Encryption.encrypt_column("A" * 200, true, false, true, -1)
raise "long_det encrypt mismatch: #{got_long_det}" unless got_long_det == v_long_det

# 2. Full ActiveRecord persistence, hydration, validation, deterministic query & legacy plaintext.
Db.configure(":memory:")
ActiveRecord.adapter = SqliteAdapter
Schema.statements.each { |sql| Db.exec(sql) }
c = Credential.create!(slug: "alpha", token: "secret-1234", email: "USER@Example.COM", notes: "plain-ok")
raise "token read mismatch" unless c.token == "secret-1234"
raise "email downcase mismatch" unless c.email == "user@example.com"
raise "index read mismatch" unless c[:token] == "secret-1234"
raise "attributes read mismatch" unless c.attributes["token"] == "secret-1234"

raw_row = Db.current_dbh.execute("SELECT token, email FROM credentials WHERE slug = 'alpha'").first
raise "plaintext leaked to db: #{raw_row[0]}" if raw_row[0].include?("secret-1234")
raise "expected JSON envelope in db: #{raw_row[0]}" unless raw_row[0].start_with?('{"p":')

reloaded = Credential.find(c.id)
raise "reloaded token mismatch" unless reloaded.token == "secret-1234"
raise "reloaded email mismatch" unless reloaded.email == "user@example.com"

# Deterministic where lookup (case-insensitive via downcase: true).
found = Credential.where(email: "user@example.com").first
raise "deterministic where failed" unless found && found.id == c.id

# Validation runs on decrypted plaintext, not ciphertext length!
bad = Credential.new(slug: "short", token: "ab")
raise "short token should be invalid" if bad.valid?

# Legacy Rails 8.1 row inserted directly into SQLite decrypts seamlessly.
Db.exec("INSERT INTO credentials (slug, token, notes) VALUES ('rails81', '#{v_short_nd}', 'unencrypted-legacy')")
from_rails = Credential.find_by(slug: "rails81")
raise "rails81 token failed: #{from_rails.token.inspect}" unless from_rails.token == "hello-token"
raise "support_unencrypted_data failed: #{from_rails.notes.inspect}" unless from_rails.notes == "unencrypted-legacy"

# Key rotation: old key still decrypts, new key encrypts new writes.
ActiveRecord::Encryption.configure(
  primary_key: ["primary-test-secret-0123456789ab", "rotated-new-primary-key-01234567"],
  deterministic_key: "determ-test-secret-0123456789abc",
  key_derivation_salt: "salt-test-value-0123456789abcdef"
)
raise "rotation read old failed" unless Credential.find_by(slug: "rails81").token == "hello-token"
c2 = Credential.create!(slug: "rotated", token: "brand-new-secret")
raise "rotation read new failed" unless Credential.find(c2.id).token == "brand-new-secret"

# Tampered payload raises ActiveRecord::Encryption::Errors::Decryption (subclass of Base).
tampered = v_short_nd.sub("oq7faB", "XXXXXX")
rescued_base = false
begin
  ActiveRecord::Encryption.decrypt_column(tampered, false, false)
rescue ActiveRecord::Encryption::Errors::Base => e
  rescued_base = e.is_a?(ActiveRecord::Encryption::Errors::Decryption)
end
raise "tampered ciphertext did not raise Decryption < Base" unless rescued_base

# Finding [1]: extend_queries expands deterministic lookups to include legacy plaintext when allowed.
ActiveRecord::Encryption.configure(
  primary_key: "primary-test-secret-0123456789ab",
  deterministic_key: "determ-test-secret-0123456789abc",
  key_derivation_salt: "salt-test-value-0123456789abcdef",
  support_unencrypted_data: true,
  extend_queries: false
)
Db.exec("INSERT INTO credentials (slug, email) VALUES ('legacy-plain', 'legacy@example.com')")
raise "extend_queries=false should not match legacy plaintext" unless Credential.where(email: "legacy@example.com").to_a.empty?
ActiveRecord::Encryption.configure(extend_queries: true)
legacy_hit = Credential.where(email: "LEGACY@example.com").first
raise "extend_queries=true did not match legacy plaintext" unless legacy_hit && legacy_hit.slug == "legacy-plain"
raise "legacy email read failed" unless legacy_hit.email == "legacy@example.com"
both_hits = Credential.where(email: ["legacy@example.com", "user@example.com"]).map(&:slug).sort
raise "extend_queries array lookup mismatch: #{both_hits.inspect}" unless both_hits == ["alpha", "legacy-plain"]
ActiveRecord::Encryption.configure(support_unencrypted_data: false, extend_queries: false)

# Finding [2]: invalid Base64 and tampered `"c":true` raise Errors::Decryption (not ArgumentError/Zlib::Error),
# and fall back to raw string when allow_plain is enabled.
bad_b64 = '{"p":"***not-base64***","h":{"iv":"fZB6qw6hfNPwUbp2","at":"oq7faBzakeojsD0ESNHgig=="}}'
got_b64_err = begin
  ActiveRecord::Encryption.decrypt_column(bad_b64, false, false)
  nil
rescue ActiveRecord::Encryption::Errors::Decryption => e
  e
end
raise "invalid base64 did not raise Errors::Decryption" unless got_b64_err
raise "invalid base64 allow_plain fallback failed" unless ActiveRecord::Encryption.decrypt_column(bad_b64, false, true) == bad_b64

bad_zlib = v_short_nd.sub('"}}', '","c":true}}')
got_zlib_err = begin
  ActiveRecord::Encryption.decrypt_column(bad_zlib, false, false)
  nil
rescue ActiveRecord::Encryption::Errors::Decryption => e
  e
end
raise "tampered c:true did not raise Errors::Decryption" unless got_zlib_err
raise "tampered c:true allow_plain fallback failed" unless ActiveRecord::Encryption.decrypt_column(bad_zlib, false, true) == bad_zlib

# Finding [3]: legacy string matching outer JSON shape falls back to plaintext when allow_plain is true.
empty_envelope = '{"p":"","h":{"iv":"","at":""}}'
got_hdr_err = begin
  ActiveRecord::Encryption.decrypt_column(empty_envelope, false, false)
  nil
rescue ActiveRecord::Encryption::Errors::Decryption => e
  e
end
raise "empty envelope should raise when allow_plain=false" unless got_hdr_err
raise "empty envelope allow_plain fallback failed" unless ActiveRecord::Encryption.decrypt_column(empty_envelope, false, true) == empty_envelope
raise "tampered allow_plain fallback failed" unless ActiveRecord::Encryption.decrypt_column(tampered, false, true) == tampered

# Finding [4]: encoding header `"e"` restores original encoding (real Rails 8.1 ISO-8859-1 vector + round-trip).
v_latin1 = '{"p":"F30B2g==","h":{"iv":"yxCLO/7U2O6hxTB4","at":"5+IfXyHMf7nc2dYcKgyeIw==","e":"SVNPLTg4NTktMQ=="}}'
dec_latin1 = ActiveRecord::Encryption.decrypt_column(v_latin1, false, false)
raise "latin1 encoding mismatch: #{dec_latin1.encoding.name}" unless dec_latin1.encoding.name == "ISO-8859-1"
raise "latin1 bytes mismatch: #{dec_latin1.bytes.inspect}" unless dec_latin1.bytes == [99, 97, 102, 233]
latin1_src = "caf\xE9".dup.force_encoding("ISO-8859-1")
rt_latin1_ct = ActiveRecord::Encryption.encrypt_column(latin1_src, false, false, true, -1)
raise "expected Base64 encoding header in #{rt_latin1_ct}" unless rt_latin1_ct.include?('"e":"SVNPLTg4NTktMQ=="')
rt_latin1 = ActiveRecord::Encryption.decrypt_column(rt_latin1_ct, false, false)
raise "round-trip latin1 mismatch: #{rt_latin1.encoding.name} #{rt_latin1.bytes.inspect}" unless rt_latin1.encoding.name == "ISO-8859-1" && rt_latin1.bytes == [99, 97, 102, 233]

# Finding [5]: multiple deterministic keys raise Errors::Configuration.
ActiveRecord::Encryption.configure(
  primary_key: ["primary-test-secret-0123456789ab", "rotated-new-primary-key-01234567"],
  deterministic_key: ["determ-test-secret-0123456789abc", "determ-second-key-0123456789abcd"],
  key_derivation_salt: "salt-test-value-0123456789abcdef"
)
got_multi_det_err = begin
  ActiveRecord::Encryption.encrypt_column("hello", true, false, true, -1)
  nil
rescue ActiveRecord::Encryption::Errors::Configuration => e
  e
end
raise "multiple deterministic keys did not raise Errors::Configuration" unless got_multi_det_err

puts "AR_ENCRYPTION_OK"
"#;
    std::fs::write(out_ruby.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_ruby.join("_probe.rb"))
        .current_dir(&out_ruby)
        .env("SECRET_KEY_BASE", "a".repeat(64))
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("AR_ENCRYPTION_OK"),
        "ruby probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn non_ruby_target_refuses_encrypts() {
    let app = App::new();
    let (ok, err, _out) = app.emit("rust");
    assert!(!ok, "rust target should refuse encrypts:\n{err}");
    assert!(
        err.contains("is encrypted only on the Ruby family and Spinel"),
        "{err}"
    );
}

#[test]
fn unmodeled_encrypts_options_remain_refused() {
    let app = App::new();
    app.write(
        "app/models/credential.rb",
        "class Credential < ApplicationRecord\n  encrypts :token, previous: [{ deterministic: true }]\nend\n",
    );
    let (ok, err, _out) = app.emit("spinel");
    assert!(!ok, "unmodeled previous: option must stay refused:\n{err}");
    assert!(err.contains("error[unsupported]: encrypts"), "{err}");
}

#[test]
fn encrypts_on_json_and_temporal_columns_is_refused() {
    for (col_decl, encrypts_line) in [
        ("t.json :payload", "encrypts :payload"),
        ("t.jsonb :payload", "encrypts :payload"),
        ("t.date :payload", "encrypts :payload"),
        ("t.datetime :payload", "encrypts :payload"),
        ("t.time :payload", "encrypts :payload"),
        ("t.interval :payload", "encrypts :payload"),
        ("t.jsonb :payload", "encrypts :token, :payload"),
    ] {
        let app = App::new();
        app.write(
            "db/schema.rb",
            &format!(
                "ActiveRecord::Schema[8.1].define do\n  create_table :credentials do |t|\n    t.string :token\n    {col_decl}\n  end\nend\n"
            ),
        );
        app.write(
            "app/models/credential.rb",
            &format!("class Credential < ApplicationRecord\n  {encrypts_line}\nend\n"),
        );
        let (ok, err, out) = app.emit("spinel");
        assert!(!ok && !out.exists(), "{col_decl} / {encrypts_line} should be refused:\n{err}");
        assert!(err.contains("error[unsupported]: encrypts"), "{col_decl}: {err}");
    }
}

#[test]
fn inherited_app_defined_encrypts_preserves_application_dispatch() {
    let app = App::new();
    // Remove encryption initializer so any accidental framework encryption raises Errors::Configuration.
    let _ = std::fs::remove_file(app.0.join("config/initializers/active_record_encryption.rb"));
    app.write(
        "app/models/application_record.rb",
        "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n  def self.encrypts(_name) = nil\nend\n",
    );
    app.write(
        "app/models/credential.rb",
        "class Credential < ApplicationRecord\n  encrypts :token\nend\n",
    );

    let (ok_spinel, err_spinel, out_spinel) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");
    assert!(!out_spinel.join("runtime/active_record_encryption.rb").exists());

    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    assert!(!out_ruby.join("runtime/active_record_encryption.rb").exists());

    let probe = r#"
require_relative "boot"
Db.configure(":memory:")
ActiveRecord.adapter = SqliteAdapter
Schema.statements.each { |sql| Db.exec(sql) }
c = Credential.create!(slug: "plain", token: "raw-value")
raise "expected plaintext token" unless c.token == "raw-value"
raw = Db.current_dbh.execute("SELECT token FROM credentials WHERE slug = 'plain'").first[0]
raise "unexpectedly encrypted: #{raw}" unless raw == "raw-value"
puts "INHERITED_ENCRYPTS_OK"
"#;
    std::fs::write(out_ruby.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_ruby.join("_probe.rb"))
        .current_dir(&out_ruby)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("INHERITED_ENCRYPTS_OK"),
        "inherited app-defined encrypts probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn repeated_encrypts_not_null_unset_default_scope_and_case_insensitive_uniqueness() {
    let app = App::new();
    app.write(
        "db/schema.rb",
        r#"ActiveRecord::Schema[8.1].define do
  create_table :credentials do |t|
    t.string :slug, null: false
    t.string :token
    t.string :required_token, null: false
    t.string :seeded_token
    t.string :email
  end
end
"#,
    );
    app.write(
        "app/models/credential.rb",
        r#"class Credential < ApplicationRecord
  encrypts :token
  encrypts :token, deterministic: true
  encrypts :required_token
  encrypts :seeded_token, deterministic: true
  encrypts :email, deterministic: true, downcase: true

  default_scope { where(seeded_token: "from-scope") }

  validates :slug, presence: true
  validates :required_token, presence: true
  validates :email, uniqueness: { case_sensitive: false }, allow_nil: true
end
"#,
    );

    let (ok_spinel, err_spinel, _) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");

    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");

    let probe = r#"
require_relative "boot"
Db.configure(":memory:")
ActiveRecord.adapter = SqliteAdapter
Schema.statements.each { |sql| Db.exec(sql) }

# Finding [9]: unset NOT NULL encrypted column returns nil instead of raising Errors::Decryption,
# fails presence validation cleanly, and hits DB NOT NULL if saved without validation.
unset = Credential.new(slug: "unset")
raise "unset NOT NULL read should be nil, got #{unset.required_token.inspect}" unless unset.required_token.nil?
raise "unset NOT NULL should fail presence validation" if unset.valid?
not_null_raised = false
begin
  unset.save_after_validation
rescue StandardError => e
  not_null_raised = e.message.include?("NOT NULL")
end
raise "saving unset NOT NULL encrypted column did not hit DB NOT NULL" unless not_null_raised

# Finding [10]: default_scope default on encrypted column is encrypted on new, readable without raising,
# and stored as ciphertext in DB.
raise "default_scope seed mismatch: #{unset.seeded_token.inspect}" unless unset.seeded_token == "from-scope"
custom = Credential.new(slug: "custom", required_token: "req-0", seeded_token: "override")
raise "explicit override mismatch: #{custom.seeded_token.inspect}" unless custom.seeded_token == "override"

# Finding [8]: repeated `encrypts :token` then `encrypts :token, deterministic: true` uses one effective
# deterministic option set for both assignment and `where`.
c1 = Credential.create!(slug: "one", token: "det-token-1", required_token: "req-1", email: "Alice@Example.COM")
raw_seeded = Db.current_dbh.execute("SELECT seeded_token, token FROM credentials WHERE slug = 'one'").first
raise "seeded_token stored in plaintext: #{raw_seeded[0]}" if raw_seeded[0] == "from-scope" || !raw_seeded[0].start_with?('{"p":')
raise "repeated encrypts token lookup missed" unless Credential.where(token: "det-token-1").first&.id == c1.id
raise "default_scope query missed encrypted seeded row" unless Credential.all.map(&:slug) == ["one"]

# Finding [11]: case_sensitive: false uniqueness on deterministic+downcase encrypted column rejects duplicates
# differing only in case.
dup_lower = Credential.new(slug: "two", required_token: "req-2", email: "alice@example.com")
raise "case-insensitive uniqueness missed lowercase duplicate" if dup_lower.valid?
dup_upper = Credential.new(slug: "three", required_token: "req-3", email: "ALICE@EXAMPLE.COM")
raise "case-insensitive uniqueness missed uppercase duplicate" if dup_upper.valid?
distinct = Credential.new(slug: "four", required_token: "req-4", email: "bob@example.com")
raise "distinct email should be valid" unless distinct.valid?

puts "COMBINED_ENCRYPTS_OK"
"#;
    std::fs::write(out_ruby.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_ruby.join("_probe.rb"))
        .current_dir(&out_ruby)
        .env("SECRET_KEY_BASE", "a".repeat(64))
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("COMBINED_ENCRYPTS_OK"),
        "combined probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

#[test]
fn unsupported_case_insensitive_uniqueness_on_encrypted_column_is_refused() {
    for decl in [
        "encrypts :email, deterministic: true",
        "encrypts :email",
    ] {
        let app = App::new();
        app.write(
            "app/models/credential.rb",
            &format!(
                "class Credential < ApplicationRecord\n  {decl}\n  validates :email, uniqueness: {{ case_sensitive: false }}\nend\n"
            ),
        );
        let (ok, err, out) = app.emit("spinel");
        assert!(!ok && !out.exists(), "{decl} with case_sensitive: false should be refused:\n{err}");
        assert!(err.contains("error[unsupported]: uniqueness"), "{decl}: {err}");
    }
}

#[test]
fn app_method_reference_loads_encryption_runtime_and_clean_app_omits_it() {
    // App with NO `encrypts` and NO initializer, calling `ActiveRecord::Encryption.config` in a model method.
    let app = App::new();
    let _ = std::fs::remove_file(app.0.join("config/initializers/active_record_encryption.rb"));
    app.write(
        "app/models/credential.rb",
        r#"class Credential < ApplicationRecord
  def self.encryption_threshold
    ActiveRecord::Encryption.config.compression_threshold
  end
end
"#,
    );
    let (ok_spinel, err_spinel, out_spinel) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");
    assert!(out_spinel.join("runtime/active_record_encryption.rb").exists());

    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    assert!(out_ruby.join("runtime/active_record_encryption.rb").exists());

    let probe = r#"
require_relative "boot"
raise "unexpected threshold" unless Credential.encryption_threshold == 140
puts "APP_METHOD_REF_OK"
"#;
    std::fs::write(out_ruby.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_ruby.join("_probe.rb"))
        .current_dir(&out_ruby)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("APP_METHOD_REF_OK"),
        "app method ref probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Clean app with no encryption references omits the encryption runtime.
    app.write("app/models/credential.rb", "class Credential < ApplicationRecord\nend\n");
    let (ok_clean, err_clean, out_clean) = app.emit("ruby");
    assert!(ok_clean, "clean emit failed:\n{err_clean}");
    assert!(!out_clean.join("runtime/active_record_encryption.rb").exists());
    let boot = std::fs::read_to_string(out_clean.join("boot.rb")).unwrap();
    assert!(!boot.contains("active_record_encryption"), "{boot}");
}

#[test]
fn rails_application_configure_encryption_initializer_runs_at_boot() {
    let app = App::new();
    app.write(
        "config/initializers/active_record_encryption.rb",
        r##"Rails.application.configure do
  generator = ActiveSupport::KeyGenerator.new(
    Rails.application.secret_key_base,
    hash_digest_class: OpenSSL::Digest::SHA256
  )
  derived = ->(name) { generator.generate_key("active_record_encryption/#{name}", 32).unpack1("H*") }

  %i[primary_key deterministic_key key_derivation_salt].each do |name|
    config.active_record.encryption[name] = ENV["ACTIVE_RECORD_ENCRYPTION_#{name.upcase}"].presence || derived.call(name)
  end
end
"##,
    );

    let (ok_spinel, err_spinel, out_spinel) = app.emit("spinel");
    assert!(ok_spinel, "spinel emit failed:\n{err_spinel}");
    assert!(
        !err_spinel.contains("unconsumed_initializer"),
        "expected configure initializer to be consumed on spinel:\n{err_spinel}"
    );
    assert!(out_spinel.join("runtime/active_record_encryption.rb").exists());

    let (ok_ruby, err_ruby, out_ruby) = app.emit("ruby");
    assert!(ok_ruby, "ruby emit failed:\n{err_ruby}");
    assert!(
        !err_ruby.contains("unconsumed_initializer"),
        "expected configure initializer to be consumed:\n{err_ruby}"
    );
    let inits = std::fs::read_to_string(out_ruby.join("config/initializers.rb")).unwrap();
    assert!(
        inits.contains("ActiveRecord::Encryption.config[name] ="),
        "expected rewritten ActiveRecord::Encryption.config assignment:\n{inits}"
    );

    let probe = r##"
ENV["SECRET_KEY_BASE"] = "test-secret-key-base-for-encryption"
require_relative "boot"
Db.configure(":memory:")
Schema.statements.each { |sql| Db.exec(sql) }
ActiveRecord.adapter = SqliteAdapter

raise "missing primary_key" if ActiveRecord::Encryption.config[:primary_key].to_s.empty?
raise "missing deterministic_key" if ActiveRecord::Encryption.config[:deterministic_key].to_s.empty?
raise "missing salt" if ActiveRecord::Encryption.config[:key_derivation_salt].to_s.empty?

c = Credential.create!(slug: "demo", token: "s3cr3t-token", email: "Ada@Example.com")
reloaded = Credential.find(c.id)
raise "token mismatch: #{reloaded.token.inspect}" unless reloaded.token == "s3cr3t-token"
raise "email mismatch: #{reloaded.email.inspect}" unless reloaded.email == "ada@example.com"
found = Credential.find_by(email: "ADA@EXAMPLE.COM")
raise "deterministic lookup failed" unless found && found.id == c.id
puts "RAILS_CONFIGURE_ENCRYPTION_OK"
"##;
    std::fs::write(out_ruby.join("_probe.rb"), probe).unwrap();
    let run = Command::new("ruby")
        .arg(out_ruby.join("_probe.rb"))
        .current_dir(&out_ruby)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        run.status.success() && stdout.contains("RAILS_CONFIGURE_ENCRYPTION_OK"),
        "rails configure encryption probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const CONFIGURE_ENCRYPTION_LINE: &str = "  config.active_record.encryption.primary_key = \"k\" * 32\n";

// A jump or a bare call needing the application as self is not unwrapped to the initializers file's top level.
#[test]
fn a_configure_block_that_jumps_or_needs_application_self_is_left_on_the_ledger() {
    for (label, extra) in [("bare self call", "  puts secret_key_base\n"), ("next", "  next if ENV[\"SKIP_ENCRYPTION\"]\n")] {
        let app = App::new();
        app.write(
            "config/initializers/active_record_encryption.rb",
            &format!("Rails.application.configure do\n{extra}{CONFIGURE_ENCRYPTION_LINE}end\n"),
        );
        let (_, _, out_ruby) = app.emit("ruby");
        let inits = std::fs::read_to_string(out_ruby.join("config/initializers.rb")).unwrap_or_default();
        assert!(!inits.contains("ActiveRecord::Encryption.config.primary_key"), "{label}: unwrapped:\n{inits}");
    }
}

// A `return` leaves the method even inside a loop, and the unwrapped initializers file has none.
#[test]
fn a_configure_block_returning_from_a_loop_is_left_on_the_ledger() {
    let app = App::new();
    app.write(
        "config/initializers/active_record_encryption.rb",
        &format!("Rails.application.configure do\n  while ENV[\"SKIP_ENCRYPTION\"]\n    return\n  end\n{CONFIGURE_ENCRYPTION_LINE}end\n"),
    );
    let (_, _, out_ruby) = app.emit("ruby");
    let inits = std::fs::read_to_string(out_ruby.join("config/initializers.rb")).unwrap_or_default();
    assert!(!inits.contains("ActiveRecord::Encryption.config.primary_key"), "unwrapped:\n{inits}");
}
