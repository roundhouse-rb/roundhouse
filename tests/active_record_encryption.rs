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
