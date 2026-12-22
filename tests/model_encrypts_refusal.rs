//! Encryption declarations must not disappear into plaintext persistence.
#[path = "support/scratch.rs"]
mod scratch;

use std::path::PathBuf;
use std::process::Command;

struct App(PathBuf);

impl App {
    fn new(body: &str) -> Self {
        let app = Self(scratch::dir("roundhouse-encrypts"));
        app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\n  create_table :credentials do |t|\n    t.string :token\n    t.string :secret\n  end\nend\n");
        app.write(
            "config/routes.rb",
            "Rails.application.routes.draw do\nend\n",
        );
        app.write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        );
        app.write(
            "app/models/credential.rb",
            &format!("class Credential < ApplicationRecord\n{body}\nend\n"),
        );
        app
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }

    fn emit(&self, target: &str, permissive: bool) -> (bool, String, PathBuf) {
        let out = self
            .0
            .join(if permissive { "permissive" } else { "strict" })
            .join(target);
        // The writer leaves files it did not write, so a reused path would
        // let a later check read an earlier emit's output.
        match std::fs::remove_dir_all(&out) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("remove {}: {e}", out.display()),
            _ => {}
        }
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_roundhouse"));
        cmd.args(["--target", target])
            .arg(&self.0)
            .arg("-o")
            .arg(&out);
        if permissive {
            cmd.arg("--allow-unsupported");
        }
        let result = cmd.output().expect("run roundhouse");
        (
            result.status.success(),
            String::from_utf8_lossy(&result.stderr).into_owned(),
            out,
        )
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn encryption_errors(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.contains("error[unsupported]: encrypts "))
        .collect()
}

fn assert_refused(app: &App, source: &str, line: usize) {
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok, "strict emission succeeded: {err}");
    let errors = encryption_errors(&err);
    assert_eq!(errors.len(), 1, "{err}");
    assert!(
        errors[0].contains(&format!("{source}:{line}:3: error[unsupported]")),
        "{err}"
    );
    assert!(
        errors[0].contains("is not modelled, so its effect would be dropped from the output"),
        "{err}"
    );
    assert!(
        !out.exists(),
        "refused output was written to {}",
        out.display()
    );
}

#[test]
fn strict_refuses_each_argument_shape_at_the_declaration() {
    for declaration in [
        "self.encrypts :token",
        "Credential.encrypts :token",
        "::Credential.encrypts :token",
        "encrypts :token, support_unencrypted_data: true, previous: [{ deterministic: true }]",
        "encrypts :token, **OPTIONS",
        "encrypts(*[:token, :secret], deterministic: true)",
    ] {
        let app = App::new(&format!("  {declaration}"));
        assert_refused(&app, "app/models/credential.rb", 2);
    }
}

#[test]
fn distinct_declarations_have_distinct_source_errors() {
    let app = App::new("  encrypts :token, previous: [{ deterministic: true }]\n  encrypts :secret, key_provider: CustomProvider");
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok, "{err}");
    assert_eq!(encryption_errors(&err).len(), 2, "{err}");
    for line in [2, 3] {
        assert!(
            err.contains(&format!(
                "credential.rb:{line}:3: error[unsupported]: encrypts"
            )),
            "{err}"
        );
    }
    assert!(!out.exists());
}

#[test]
fn permissive_emission_keeps_the_warning_and_writes_the_model() {
    let app = App::new("  encrypts :token, :secret, previous: [{ deterministic: true }]");
    let (ok, err, out) = app.emit("spinel", true);
    assert!(ok, "{err}");
    assert!(encryption_errors(&err).is_empty(), "{err}");
    assert_eq!(
        err.lines()
            .filter(|l| l.contains("warning[unsupported]: encrypts "))
            .count(),
        1,
        "{err}"
    );
    let model = std::fs::read_to_string(out.join("app/models/credential.rb")).unwrap();
    assert!(model.contains("def token="), "{model}");
}

#[test]
fn inherited_encryption_refuses_at_its_original_declaration() {
    let app = App::new("");
    app.write("app/models/encrypted_record.rb", "class EncryptedRecord < ApplicationRecord\n  self.abstract_class = true\n  self.table_name = \"credentials\"\n  encrypts :token\nend\n");
    app.write(
        "app/models/credential.rb",
        "class Credential < EncryptedRecord\nend\n",
    );
    assert_refused(&app, "app/models/encrypted_record.rb", 4);
}

#[test]
fn included_concern_encryption_refuses_at_its_original_declaration() {
    let app = App::new("  include TokenEncryption");
    app.write("app/models/concerns/token_encryption.rb", "module TokenEncryption\n  extend ActiveSupport::Concern\n  included do\n    self.encrypts :token\n  end\nend\n");
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok, "{err}");
    let errors = encryption_errors(&err);
    assert_eq!(errors.len(), 1, "{err}");
    assert!(
        errors[0].contains("app/models/concerns/token_encryption.rb:4:5: error[unsupported]"),
        "{err}"
    );
    assert!(!out.exists());
}

#[test]
fn hooks_refuse_at_the_call_on_the_model_parameter() {
    let app = App::new("");
    app.write("app/models/credential.rb", "class Credential < EncryptedRecord\n  include TokenEncryption\nend\n");
    app.write(
        "app/models/concerns/token_encryption.rb",
        "module TokenEncryption\n  def self.included(record)\n    record.encrypts :secret\n  end\nend\n",
    );
    app.write("app/models/encrypted_record.rb", "class EncryptedRecord < ApplicationRecord\n  self.abstract_class = true\n  def self.inherited(child)\n    super\n    child.encrypts :token unless child.abstract_class?\n  end\nend\n");

    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert_eq!(encryption_errors(&err).len(), 2, "{err}");
    for location in ["concerns/token_encryption.rb:3:5", "models/encrypted_record.rb:5:5"] {
        assert!(err.contains(&format!("{location}: error[unsupported]: encrypts ")), "{err}");
    }
}

#[test]
fn qualified_model_declarations_must_be_claimed_in_their_actual_form() {
    for (name, args) in [
        ("attribute", ":token, CustomType.new"),
        ("serialize", ":data, coder: CustomCoder"),
        ("store", ":settings, coder: JSON"),
        ("has_rich_text", ":body, encrypted: true"),
        ("custom_registration", ":token"),
    ] {
        for receiver in ["self", "Credential"] {
            let app = App::new(&format!("  {receiver}.{name} {args}"));
            app.write(
                "db/schema.rb",
                r#"ActiveRecord::Schema[8.1].define do
  create_table :credentials do |t|
    t.string :token
    t.text :data
    t.text :settings
  end
  create_table :action_text_rich_texts do |t|
    t.string :name
    t.text :body
    t.string :record_type
    t.bigint :record_id
  end
end
"#,
            );
            app.write(
                "app/types/custom_type.rb",
                r#"class CustomType < ActiveModel::Type::Value
  def serialize(value) = "wire:#{value}"
  def deserialize(value) = value.to_s.delete_prefix("wire:")
end
"#,
            );
            app.write(
                "app/models/custom_coder.rb",
                r#"class CustomCoder
  def self.dump(value) = "coded:#{value}"
  def self.load(value) = value.to_s.delete_prefix("coded:")
end
"#,
            );
            let (ok, err, out) = app.emit("spinel", false);
            assert!(!ok && !out.exists(), "{receiver}.{name}: {err}");
            let location = format!("models/credential.rb:2:3: error[unsupported]: {name} ");
            assert_eq!(err.matches(&location).count(), 1, "{err}");
        }
    }
}

#[test]
fn a_later_singleton_definition_cannot_claim_an_earlier_declaration() {
    for call in ["encrypts :token", "self.encrypts :token", "Credential.encrypts :token"] {
        let app = App::new(&format!("  {call}\n  def self.encrypts(_name) = nil"));
        assert_refused(&app, "app/models/credential.rb", 2);

        // Ruby runs a conditional's call before the definition too.
        let app = App::new(&format!("  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    {call}\n  end\n  def self.encrypts(_name) = nil"));
        let (ok, err, out) = app.emit("spinel", false);
        assert!(!ok && !out.exists(), "{call}: {err}");
        let errors = encryption_errors(&err);
        assert_eq!(errors.len(), 1, "{err}");
        assert!(errors[0].contains("credential.rb:3:5: error[unsupported]"), "{err}");

        // A parent's own `encrypts` answers that call, so the program still emits.
        app.write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n  def self.encrypts(*) = nil\nend\n",
        );
        let (ok, err, _) = app.emit("spinel", false);
        assert!(ok && encryption_errors(&err).is_empty(), "{call}: {err}");
    }
}

#[test]
fn another_openings_definition_cannot_admit_a_conditional_declaration() {
    let conditional = "  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    self.encrypts :token\n  end";
    let definition = "  def self.encrypts(*names)\n    names\n  end";
    let opening = |body: &str| format!("class Credential < ApplicationRecord\n{body}\nend\n");
    // Either opening may load first, so neither file's definition admits the other's call.
    for reopening in ["app/models/credential_ext.rb", "lib/credential_ext.rb"] {
        for (model_body, reopened, at) in [
            (conditional, definition, "/credential.rb:3:5"),
            (definition, conditional, "/credential_ext.rb:3:5"),
        ] {
            let app = App::new(model_body);
            app.write(reopening, &opening(reopened));
            let (ok, err, out) = app.emit("spinel", false);
            assert!(!ok && !out.exists(), "{reopening}, call at {at}: {err}");
            let errors = encryption_errors(&err);
            assert_eq!(errors.len(), 1, "{err}");
            assert!(errors[0].contains(&format!("{at}: error[unsupported]")), "{err}");
        }
    }
    // A concern's `encrypts` exists once its `include` has run.
    let concern = "module TokenEncryption\n  extend ActiveSupport::Concern\n  class_methods do\n    def encrypts(*names)\n      names\n    end\n  end\nend\n";
    for (body, refused) in [
        (format!("  include TokenEncryption\n{conditional}"), false),
        (format!("{conditional}\n  include TokenEncryption"), true),
    ] {
        let app = App::new(&body);
        app.write("app/models/concerns/token_encryption.rb", concern);
        let (ok, err, out) = app.emit("spinel", false);
        assert_eq!(ok, !refused, "{body}\n{err}");
        assert_eq!(out.exists(), ok);
        assert_eq!(encryption_errors(&err).len(), usize::from(refused), "{err}");
    }
}

#[test]
fn only_a_directly_included_concern_that_defines_encrypts_supplies_it() {
    let conditional = "  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    self.encrypts :token\n  end";
    let concerns = [
        ("token_encryption", "module TokenEncryption\n  extend ActiveSupport::Concern\n  class_methods do\n    def encrypts(*)\n      nil\n    end\n  end\nend\n"),
        ("wrapper", "module Wrapper\n  extend ActiveSupport::Concern\n  include TokenEncryption\nend\n"),
        ("outer", "module Outer\n  extend ActiveSupport::Concern\n  include Wrapper\nend\n"),
        ("plain_wrapper", "module PlainWrapper\n  include TokenEncryption\nend\n"),
        ("twice_extended", "module TwiceExtended\n  extend ActiveSupport::Concern\n  include TokenEncryption\n  extend ActiveSupport::Concern\nend\n"),
    ];
    // A concern's dependencies are not followed. Rails installs them with the
    // concern, but running `extend ActiveSupport::Concern` again drops them, and
    // a plain module keeps a concern's class methods itself; both encrypt.
    for (module, supplies) in [
        ("TokenEncryption", true),
        ("Wrapper", false),
        ("Outer", false),
        ("PlainWrapper", false),
        ("TwiceExtended", false),
    ] {
        for first in [true, false] {
            let (body, line) = if first {
                (format!("  include {module}\n{conditional}"), 4)
            } else {
                (format!("{conditional}\n  include {module}"), 3)
            };
            let app = App::new(&body);
            for (file, source) in concerns {
                app.write(&format!("app/models/concerns/{file}.rb"), source);
            }
            let refused = !(first && supplies);
            let (ok, err, out) = app.emit("spinel", false);
            assert_eq!(ok, !refused, "{body}\n{err}");
            assert_eq!(out.exists(), ok);
            let at = format!("credential.rb:{line}:5: error[unsupported]: encrypts ");
            assert_eq!(err.matches(&at).count(), usize::from(refused), "{err}");
        }
    }
}

#[test]
fn a_concern_opened_more_than_once_admits_no_conditional_declaration() {
    let token = "module TokenEncryption\n  extend ActiveSupport::Concern\n  class_methods do\n    def encrypts(*)\n      nil\n    end\n  end\nend\n";
    let bare = "module Wrapper\n  extend ActiveSupport::Concern\nend\n";
    let dependent = "module Wrapper\n  extend ActiveSupport::Concern\n  include TokenEncryption\nend\n";
    let one_file = format!("{bare}\nmodule Wrapper\n  include TokenEncryption\nend\n");
    // Another opening may load after the model's include, and running `extend
    // ActiveSupport::Concern` again resets the dependencies, so Rails' result
    // depends on load order. Two openings in one file are refused too.
    for (wrapper, reopening) in [
        (bare, Some(("lib/wrapper_ext.rb", dependent))),
        (bare, Some(("app/models/concerns/wrapper_ext.rb", dependent))),
        (dependent, Some(("lib/wrapper_ext.rb", bare))),
        (one_file.as_str(), None),
    ] {
        let app = App::new("  include Wrapper\n  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    self.encrypts :token\n  end");
        app.write("app/models/concerns/token_encryption.rb", token);
        app.write("app/models/concerns/wrapper.rb", wrapper);
        if let Some((path, source)) = reopening {
            app.write(path, source);
        }
        let (ok, err, out) = app.emit("spinel", false);
        assert!(!ok && !out.exists(), "{wrapper} {reopening:?}: {err}");
        let errors = encryption_errors(&err);
        assert_eq!(errors.len(), 1, "{err}");
        assert!(errors[0].contains("credential.rb:4:5: error[unsupported]"), "{err}");
    }
}

#[test]
fn a_hook_uses_the_class_methods_installed_when_it_runs() {
    let declaration = "  def self.encrypts(_name) = nil";
    let include = "  include TokenEncryption";
    let module = "module TokenEncryption\n  def self.included(base)\n    base.encrypts :token\n  end\nend\n";
    for (body, refused) in [
        (format!("{declaration}\n{include}"), false),
        (format!("{include}\n{declaration}"), true),
        (format!("  def encrypts(_name) = nil\n{include}"), true),
    ] {
        let app = App::new(&body);
        app.write("app/models/concerns/token_encryption.rb", module);
        let (ok, err, out) = app.emit("ruby", false);
        assert_eq!(ok, !refused, "{body}\n{err}");
        assert_eq!(out.exists(), ok);
        let at = "concerns/token_encryption.rb:3:5: error[unsupported]: encrypts ";
        assert_eq!(err.matches(at).count(), usize::from(refused), "{err}");
    }
}

#[test]
fn a_hook_can_call_a_method_extended_into_an_ancestor_or_by_an_earlier_hook() {
    let helpers = "module TokenMethods\n  def encrypts(field)\n    @encrypted = field\n  end\n\n  def encrypted = @encrypted\nend\n";
    let installer = "module TokenInstaller\n  module ClassMethods\n    def encrypts(field)\n      @encrypted = field\n    end\n\n    def encrypted = @encrypted\n  end\n  def self.included(base)\n    base.extend ClassMethods\n  end\nend\n";
    let uses = "module TokenEncryption\n  def self.included(base)\n    base.encrypts :token\n  end\nend\n";
    for (parent, child) in [("  extend TokenMethods", ""), ("", "  include TokenInstaller")] {
        let app = App::new("");
        app.write("app/models/concerns/token_methods.rb", helpers);
        app.write("app/models/concerns/token_installer.rb", installer);
        app.write("app/models/concerns/token_encryption.rb", uses);
        app.write("app/models/parent_record.rb", &format!(
            "class ParentRecord < ApplicationRecord\n  self.abstract_class = true\n  self.table_name = \"credentials\"\n{parent}\nend\n"));
        app.write("app/models/credential.rb", &format!(
            "class Credential < ParentRecord\n  self.table_name = \"credentials\"\n{child}\n  include TokenEncryption\nend\n"));
        let (ok, err, out) = app.emit("ruby", false);
        assert!(ok, "{err}");
        // Loading the model runs the hook, which records its argument.
        let run = Command::new("ruby").current_dir(out).args(["-e",
            r#"require File.expand_path("app/models/credential"); abort Credential.encrypted.inspect unless Credential.encrypted == :token"#])
            .output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    }
}

#[test]
fn a_hook_calls_the_class_methods_its_own_extend_installs() {
    let module = |call: &str| format!(
        "module FeatureHook\n  module ClassMethods\n    def declare_feature(name)\n      (@features ||= []) << name\n    end\n\n    def features = @features\n  end\n\n  def self.included(base)\n    base.extend ClassMethods\n    base.{call}\n  end\nend\n");
    let app = App::new("  include FeatureHook");
    app.write("app/models/concerns/feature_hook.rb", &module("declare_feature(:enabled)"));
    assert_eq!(run_model(&app, "p Credential.features"), "[:enabled]\n");

    // A declaration that ClassMethods does not supply is still refused at its line.
    app.write("app/models/concerns/feature_hook.rb", &module("encrypts :token"));
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert_eq!(encryption_errors(&err).len(), 1, "{err}");
    assert!(err.contains("concerns/feature_hook.rb:12:5: error[unsupported]: encrypts "), "{err}");
}

#[test]
fn only_the_model_parameter_receives_the_declaration() {
    let app = App::new("  include TokenEncryption");
    app.write("app/models/other.rb", "class Other\n  def self.encrypts(_name) = nil\nend\n");
    app.write(
        "app/models/concerns/token_encryption.rb",
        r#"module TokenEncryption
  def self.included(base)
    [Other].each { |base| base.encrypts :shadowed }
    base = Other
    base.encrypts :rebound
  end
end
"#,
    );
    let (ok, err, _) = app.emit("ruby", false);
    assert!(ok, "{err}");
}

#[test]
fn a_runtime_hook_is_claimed_only_where_the_callback_runs() {
    let app = App::new("  include TokenDefault");
    app.write(
        "app/models/concerns/token_default.rb",
        r#"module TokenDefault
  def self.included(base)
    base.after_initialize :fill_token
  end
  def fill_token
    self.token = "hook"
  end
end
"#,
    );
    let (ok, err, ruby) = app.emit("ruby", false);
    assert!(ok, "{err}");
    let run = Command::new("ruby")
        .current_dir(ruby)
        .env("BLOG_DB", ":memory:")
        .args([
            "-e",
            r#"require File.expand_path("main")
Main.configure_default_adapter!
abort "callback was lost" unless Credential.new.token == "hook"
"#,
        ])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert_eq!(err.matches("concerns/token_default.rb:3:5: error[unsupported]: after_initialize ").count(), 1, "{err}");
}

#[test]
fn a_superseded_or_unused_hook_does_not_declare_on_a_model() {
    let app = App::new("  include TokenEncryption");
    app.write(
        "app/models/concerns/token_encryption.rb",
        r#"module TokenEncryption
  def self.included(base)
    base.encrypts :old
  end
  def self.included(base) = nil
end
module Unused
  def self.included(base)
    base.encrypts :unused
  end
end
"#,
    );
    let (ok, err, _) = app.emit("ruby", false);
    assert!(ok, "{err}");
}

#[test]
fn model_writers_and_declarations_keep_their_names_beside_method_missing() {
    for declaration in ["", "  self.encrypts :token\n"] {
        let app = App::new("");
        app.write("app/models/application_record.rb", &format!(
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\n{declaration}  def self.method_missing(name, *args) = :owned\nend\n"
        ));
        let (ok, err, out) = app.emit("ruby", false);
        assert_eq!(ok, declaration.is_empty(), "{err}");
        assert_eq!(out.exists(), ok);
        assert!(!err.contains("error[unsupported]: method_missing "), "{err}");
        if !ok {
            assert!(err.contains("application_record.rb:3:3: error[unsupported]: encrypts "), "{err}");
        }
    }
}

#[test]
fn a_class_name_is_resolved_where_the_call_is_written() {
    let app = App::new("  def self.register(value) = value");
    app.write(
        "app/models/archive/credential.rb",
        r#"module Archive
  class Credential < ApplicationRecord
    self.table_name = "credentials"
    ::Credential.register(:token)
    Credential.encrypts :token
  end
end
"#,
    );
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert_eq!(encryption_errors(&err).len(), 1, "{err}");
    assert!(err.contains("archive/credential.rb:5:5: error[unsupported]: encrypts "), "{err}");
    assert!(!err.contains("error[unsupported]: register "), "{err}");
}

#[test]
fn model_settings_and_executable_hook_calls_keep_their_effect() {
    let app = App::new("");
    app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\n  create_table :users_roles do |t|\n    t.string :token\n  end\nend\n");
    app.write(
        "app/models/concerns/token_helpers.rb",
        r#"module TokenHelpers
  module ClassMethods
    def label = "from hook"
  end
  def self.included(base)
    base.extend ClassMethods
  end
end
"#,
    );
    app.write(
        "app/models/credential.rb",
        r#"class Credential < ApplicationRecord
  self.table_name = "users_roles"
  include TokenHelpers
  def self.record(label)
    @recorded = label
  end
  self.record(:token)
  def self.recorded = @recorded
end
"#,
    );
    let (ok, err, out) = app.emit("ruby", false);
    assert!(ok, "{err}");
    let run = Command::new("ruby")
        .current_dir(&out)
        .args([
            "-e",
            r#"
require_relative "app/models/credential"
abort unless Credential.table_name == "users_roles"
abort unless Credential.label == "from hook" && Credential.recorded == :token
"#,
        ])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}

#[test]
fn a_shared_concern_is_reported_once_per_declaration() {
    let app = App::new("  include TokenEncryption");
    app.write("app/models/other_credential.rb", "class OtherCredential < ApplicationRecord\n  self.table_name = \"credentials\"\n  include TokenEncryption\nend\n");
    app.write("app/models/concerns/token_encryption.rb", "module TokenEncryption\n  extend ActiveSupport::Concern\n  included do\n    encrypts :token, previous: [{ deterministic: true }]\n  end\nend\n");
    let (ok, err, _) = app.emit("spinel", false);
    assert!(!ok, "{err}");
    assert_eq!(encryption_errors(&err).len(), 1, "{err}");
    assert!(
        err.contains("token_encryption.rb:4:5: error[unsupported]: encrypts"),
        "{err}"
    );
}

#[test]
fn an_app_defined_encrypts_method_keeps_its_existing_admission() {
    let app = App::new("  def self.encrypts(*names)\n    names\n  end\n  encrypts :token");
    let (ok, err, out) = app.emit("spinel", false);
    assert!(ok && out.is_dir(), "{err}");
    assert!(encryption_errors(&err).is_empty(), "{err}");
}

#[test]
fn refusal_is_shared_by_every_lowered_target_and_plain_models_still_emit() {
    for target in roundhouse::project::BuildTarget::TRANSPILE {
        let target = target.as_str();
        if ["roda", "futamura"].contains(&target) {
            continue; // These source-preserving targets bypass model lowering.
        }
        let clean = App::new("");
        let (ok, err, out) = clean.emit(target, false);
        assert!(ok && out.is_dir(), "{target} plain model: {err}");
        // Unmodeled `encrypts` options stay refused on every lowered target.
        let unmodeled = App::new("  encrypts :token, previous: [{ deterministic: true }]");
        let (ok, err, out) = unmodeled.emit(target, false);
        assert!(!ok, "{target} silently emitted unmodeled encrypts: {err}");
        assert_eq!(encryption_errors(&err).len(), 1, "{target}: {err}");
        assert!(!out.exists(), "{target}");
        // Modeled `encrypts :token` is refused on targets outside the Ruby family and Spinel.
        if !["ruby", "jruby", "spinel"].contains(&target) {
            let encrypted = App::new("  encrypts :token");
            let (ok, err, out) = encrypted.emit(target, false);
            assert!(!ok, "{target} silently emitted modeled encrypts: {err}");
            assert_eq!(encryption_errors(&err).len(), 1, "{target}: {err}");
            assert!(!out.exists(), "{target}");
        }
    }
}

#[test]
fn targets_that_bypass_lowering_keep_their_existing_behavior() {
    for target in ["roda", "futamura"] {
        let app = App::new("  encrypts :token");
        let (ok, err, out) = app.emit(target, false);
        assert!(ok && out.is_dir(), "{target}: {err}");
        assert!(encryption_errors(&err).is_empty(), "{target}: {err}");
        if target == "futamura" {
            assert!(
                std::fs::read_to_string(out.join("app/models/credential.rb"))
                    .unwrap()
                    .contains("encrypts :token")
            );
        }
    }
}

fn run_model(app: &App, script: &str) -> String {
    let (ok, err, out) = app.emit("ruby", false);
    assert!(ok, "{err}");
    let run = Command::new("ruby")
        .current_dir(out)
        .env("BLOG_DB", ":memory:")
        .args([
            "-e",
            &format!("require File.expand_path('main'); Main.configure_default_adapter!\n{script}"),
        ])
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

#[test]
fn qualified_default_scopes_apply_directly_and_through_a_concern() {
    let declaration = "self.default_scope { where(token: 'active') }";
    for in_concern in [false, true] {
        let app = App::new("");
        let body = if in_concern {
            app.write("app/models/concerns/token_scope.rb", &format!(
                "module TokenScope\n  extend ActiveSupport::Concern\n  included do\n    {declaration}\n  end\nend\n"));
            "include TokenScope"
        } else {
            declaration
        };
        app.write("app/models/credential.rb", &format!(
            "class Credential < ApplicationRecord\n  {body}\n  FOO = 1\n  self.private_constant :FOO\nend\n"));
        let rows = run_model(
            &app,
            "Credential.create!(token: 'active')\nCredential.create!(token: 'inactive')\np Credential.all.map(&:token)",
        );
        assert_eq!(rows.trim(), r#"["active"]"#);
    }
    let app = App::new("  self.default_scope { order(token: :desc) }");
    let rows = run_model(
        &app,
        "Credential.create!(token: 'a')\nCredential.create!(token: 'b')\np Credential.all.map(&:token)",
    );
    assert_eq!(rows.trim(), r#"["b", "a"]"#);
    let app = App::new("  self.default_scope(all_queries: true) { where(token: 'active') }");
    let (ok, err, _) = app.emit("ruby", false);
    assert!(
        !ok && err.contains("credential.rb:2:3: error[unsupported]: default_scope "),
        "{err}"
    );
}

#[test]
fn a_later_local_method_keeps_the_provider_available_at_the_call() {
    for from_parent in [false, true] {
        let app = App::new("");
        let (parent, setup, provider) = if from_parent {
            app.write("app/models/parent_record.rb", "class ParentRecord < ApplicationRecord\n  self.abstract_class = true\n  def self.tag_value(value); @tagged = value; end\n  def self.tagged = @tagged\nend\n");
            (
                "ParentRecord",
                "self.table_name = 'credentials'",
                "from_parent",
            )
        } else {
            app.write("app/models/concerns/tag_ext.rb", "module TagExt\n  def tag_value(value); @tagged = value; end\n  def tagged = @tagged\nend\n");
            ("ApplicationRecord", "extend TagExt", "from_ext")
        };
        for recv in ["", "self."] {
            app.write("app/models/credential.rb", &format!(
                "class Credential < {parent}\n  {setup}\n  {recv}tag_value :{provider}\n  def self.tag_value(value); @tagged = :from_local; end\nend\n"));
            assert_eq!(
                run_model(
                    &app,
                    "puts Credential.tagged\nCredential.tag_value(:later)\nputs Credential.tagged"
                ),
                format!("{provider}\nfrom_local\n")
            );
        }
    }
    let app = App::new("  self.encrypts :token\n  extend TagExt\n  def self.encrypts(_) = nil");
    app.write(
        "app/models/concerns/tag_ext.rb",
        "module TagExt\n  def encrypts(_) = nil\nend\n",
    );
    assert_refused(&app, "app/models/credential.rb", 2);
}

#[test]
fn a_model_qualified_writer_uses_the_same_setting_as_self() {
    for receiver in ["self", "Credential", "::Credential"] {
        for (setting, value) in [
            ("strict_loading_by_default", "true"),
            ("inheritance_column", ":kind"),
            ("ignored_columns", "[:secret]"),
            ("record_timestamps", "false"),
        ] {
            let app = App::new(&format!("  {receiver}.{setting} = {value}"));
            for target in ["ruby", "spinel"] {
                let (ok, err, out) = app.emit(target, false);
                assert!(
                    !ok && !out.exists(),
                    "{receiver}.{setting} on {target}: {err}"
                );
                assert!(
                    err.contains(&format!(
                        "credential.rb:2:3: error[unsupported]: {setting}= "
                    )),
                    "{err}"
                );
            }
        }
        let app = App::new(&format!(
            "  self.primary_key = :id\n  {receiver}.primary_key = :uuid"
        ));
        app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\n  create_table :credentials do |t|\n    t.string :uuid\n  end\nend\n");
        assert_eq!(run_model(&app, "puts Credential.primary_key"), "uuid\n");
        app.write("app/models/credential.rb", &format!(
            "class Credential < ApplicationRecord\n  {receiver}.primary_key = :uuid\n  self.primary_key = :id\nend\n"));
        assert_eq!(run_model(&app, "puts Credential.primary_key"), "id\n");

        // A child of an abstract class is a model, so its declaration must reach model lowering.
        app.write(
            "app/models/base_credential.rb",
            &format!(
                "class BaseCredential < ApplicationRecord\n  {}.abstract_class = true\nend\n",
                receiver.replace("Credential", "BaseCredential")
            ),
        );
        app.write(
            "app/models/credential.rb",
            "class Credential < BaseCredential\n  encrypts :token, previous: [{ deterministic: true }]\nend\n",
        );
        assert_refused(&app, "app/models/credential.rb", 2);
    }
}

#[test]
fn a_qualified_primary_key_belongs_to_its_lexically_resolved_class() {
    let app = App::new("");
    app.write("db/schema.rb", "ActiveRecord::Schema[8.1].define do\n  create_table :credentials do |t|\n    t.string :uuid\n  end\nend\n");
    app.write(
        "app/models/archive/credential.rb",
        r#"module Archive
  class Credential < ApplicationRecord
    self.table_name = "credentials"
    Credential.primary_key = :uuid
    ::Credential.primary_key = :id
  end
end
"#,
    );
    assert_eq!(
        run_model(
            &app,
            "puts ::Credential.primary_key, Archive::Credential.primary_key"
        ),
        "id\nuuid\n"
    );
}

#[test]
fn an_unrelated_extend_does_not_hide_an_inherited_method_before_a_local_definition() {
    let app = App::new("");
    app.write(
        "app/models/parent_record.rb",
        "class ParentRecord < ApplicationRecord\n  self.abstract_class = true\n  def self.tag_value(v); @tagged = v.to_s; end\n  def self.tagged = @tagged\nend\n",
    );
    app.write(
        "app/models/concerns/other_extension.rb",
        "module OtherExtension\n  def other_value = 1\nend\n",
    );
    for body in [
        "  extend OtherExtension\n  tag_value :from_parent",
        "  tag_value :from_parent\n  extend OtherExtension",
    ] {
        app.write(
            "app/models/credential.rb",
            &format!("class Credential < ParentRecord\n  self.table_name = 'credentials'\n{body}\n  def self.tag_value(v); @tagged = :from_local; end\nend\n"),
        );
        assert_eq!(run_model(&app, "p Credential.tagged"), "\"from_parent\"\n");
    }
}

#[test]
fn a_constant_receiver_cannot_borrow_another_default_scopes_claim() {
    // Rails permits explicit self for a private method, but a class constant
    // as the receiver raises even when it refers to that same class.
    let declaration = "  Credential.default_scope { where(token: 'second') }";
    for (body, line) in [
        (declaration.to_string(), 2),
        (format!("  default_scope {{ where(token: 'first') }}\n{declaration}"), 3),
    ] {
        let app = App::new(&body);
        for target in ["ruby", "spinel"] {
            let (ok, err, out) = app.emit(target, false);
            assert!(!ok && !out.exists(), "{err}");
            assert_eq!(err.matches("error[unsupported]: default_scope ").count(), 1, "{err}");
            assert!(err.contains(&format!("credential.rb:{line}:3: error[unsupported]: default_scope ")), "{err}");
        }
    }
}

#[test]
fn an_abstract_marker_in_a_reopening_applies_to_the_original_superclass() {
    for (declaration, reopening) in [("base_record", "z_settings"), ("z_base", "a_settings")] {
        for receiver in ["BaseRecord", "::BaseRecord", "self"] {
            let app = App::new("");
            app.write(
                &format!("app/models/{declaration}.rb"),
                "class BaseRecord < ApplicationRecord\nend\n",
            );
            app.write(
                &format!("app/models/{reopening}.rb"),
                &format!("class BaseRecord\n  {receiver}.abstract_class = true\nend\n"),
            );
            app.write(
                "app/models/credential.rb",
                "class Credential < BaseRecord\n  encrypts :token, previous: [{ deterministic: true }]\nend\n",
            );
            assert_refused(&app, "app/models/credential.rb", 2);
        }
    }
}

#[test]
fn explicit_self_extends_the_model_before_its_local_override() {
    let app = App::new(
        "  self.extend Registry\n  configure :ready\n  def self.configure(value); @configured = :local; end",
    );
    app.write(
        "app/models/concerns/registry.rb",
        "module Registry\n  def configure(value); @configured = value; end\n  def configured = @configured\nend\n",
    );
    assert_eq!(
        run_model(
            &app,
            "p Credential.configured\nCredential.configure(:again)\np Credential.configured"
        ),
        ":ready\n:local\n"
    );
}

#[test]
fn a_shared_synthetic_span_does_not_make_a_second_default_scope_claimed() {
    use roundhouse::diagnostic::DiagnosticKind;
    use roundhouse::dialect::ModelBodyItem;
    use roundhouse::expr::ExprNode;
    use roundhouse::span::Span;

    // Every `default_scope` gets the same synthetic span, so only the
    // expression itself can tell the claimed call from the refused one.
    let refusals = |body: &str, calls: usize| {
        let fixture = App::new(body);
        let (mut app, _) =
            roundhouse::ingest::prism::scope(|| roundhouse::ingest::ingest_app(&fixture.0).unwrap());
        roundhouse::analyze::Analyzer::new(&app).analyze(&mut app);
        let model = app
            .models
            .iter_mut()
            .find(|m| m.name.0.as_str() == "Credential")
            .unwrap();
        let mut scopes = 0;
        for item in &mut model.body {
            if let ModelBodyItem::Unknown { expr, .. } = item
                && let ExprNode::Send { method, .. } = &*expr.node
                && method.as_str() == "default_scope"
            {
                expr.span = Span::synthetic();
                scopes += 1;
            }
        }
        assert_eq!(scopes, calls, "{body}");
        let errors = roundhouse::analyze::diagnose(&app);
        errors
            .iter()
            .filter(|d| matches!(&d.kind,
        DiagnosticKind::Unsupported { construct, .. } if construct.as_str() == "default_scope"))
            .count()
    };
    let bare = "  default_scope { where(token: 'first') }";
    let qualified = "  Credential.default_scope { where(token: 'private') }";
    assert_eq!(refusals(bare, 1), 0, "the bare call is claimed");
    assert_eq!(refusals(qualified, 1), 1, "the constant receiver is refused");
    assert_eq!(refusals(&format!("{bare}\n{qualified}"), 2), 1, "each keeps its own result");
}

#[test]
fn a_grandchild_uses_the_nearest_inherited_hook() {
    for (middle_hook, reopen, inherits) in [
        ("", false, true),
        ("", true, true),
        ("  def self.inherited(child) = nil\n", true, false),
    ] {
        let app = App::new("");
        app.write(
            "app/models/base_record.rb",
            "class BaseRecord < ApplicationRecord\n  self.abstract_class = true\n  def self.inherited(child)\n    super\n    child.encrypts :token if child.name == 'Credential'\n  end\nend\n",
        );
        // An intermediate class in a support file is indexed as a library class.
        app.write(
            "lib/registration.rb",
            &format!("class Registration\nend\nclass MidRecord < BaseRecord\n  self.abstract_class = true\n{middle_hook}end\n"),
        );
        if reopen {
            app.write(
                "lib/z_registration.rb",
                "class ZRegistration\nend\nclass MidRecord\n  def self.label = :mid\nend\n",
            );
        }
        app.write(
            "app/models/credential.rb",
            "class Credential < MidRecord\nend\n",
        );
        if inherits {
            for target in ["ruby", "spinel"] {
                let (ok, err, out) = app.emit(target, false);
                assert!(!ok && !out.exists(), "{err}");
                let errors = encryption_errors(&err);
                assert_eq!(errors.len(), 1, "{err}");
                assert!(errors[0].contains("base_record.rb:5:5:"), "{err}");
                assert!(errors[0].contains("on `Credential`"), "{err}");
            }
        } else {
            assert_eq!(run_model(&app, "puts Credential.name"), "Credential\n");
        }
    }
}

#[test]
fn a_reopening_only_applies_its_last_abstract_write_to_the_resolved_owner() {
    for (settings, abstract_base) in [
        ("ForeignRecord.abstract_class = true", false),
        (
            "BaseRecord.abstract_class = true\n  BaseRecord.abstract_class = false",
            false,
        ),
        (
            "BaseRecord.abstract_class = false\n  BaseRecord.abstract_class = true",
            true,
        ),
    ] {
        let app = App::new("");
        app.write(
            "app/models/base_record.rb",
            "class BaseRecord < ApplicationRecord\nend\n",
        );
        app.write(
            "app/models/foreign_record.rb",
            "class ForeignRecord < ApplicationRecord\nend\n",
        );
        app.write(
            "app/models/z_settings.rb",
            &format!("class BaseRecord\n  {settings}\nend\n"),
        );
        app.write(
            "app/models/credential.rb",
            "class Credential < BaseRecord\nend\n",
        );
        let (ir, _) =
            roundhouse::ingest::prism::scope(|| roundhouse::ingest::ingest_app(&app.0).unwrap());
        assert_eq!(
            ir.models
                .iter()
                .any(|model| model.name.0.as_str() == "Credential"),
            abstract_base,
            "{settings}"
        );
    }
}

#[test]
fn a_respond_to_guard_cannot_hide_encryption_missing_from_the_target() {
    let app = App::new("  include TokenEncryption");
    app.write(
        "app/models/concerns/token_encryption.rb",
        "module TokenEncryption\n  def self.included(base)\n    base.encrypts(:token) if base.respond_to?(:encrypts)\n  end\nend\n",
    );
    for target in ["ruby", "spinel"] {
        let (ok, err, out) = app.emit(target, false);
        assert!(!ok && !out.exists(), "{err}");
        let errors = encryption_errors(&err);
        assert_eq!(errors.len(), 1, "{err}");
        assert!(errors[0].contains("token_encryption.rb:3:5:"), "{err}");
    }
}

#[test]
fn a_primary_abstract_class_marker_on_an_explicit_receiver_still_emits() {
    for receiver in ["self", "ApplicationRecord"] {
        let app = App::new("");
        app.write(
            "app/models/application_record.rb",
            &format!("class ApplicationRecord < ActiveRecord::Base\n  {receiver}.primary_abstract_class\nend\n"),
        );
        assert_eq!(run_model(&app, "puts Credential.table_name"), "credentials\n", "{receiver}");
    }
}

#[test]
fn a_reopening_that_clears_the_abstract_marker_keeps_the_declared_base() {
    // Rails reads the parent's marker when the child is declared. The
    // declaration's marker decides here, which matches a reopening loaded last.
    // Saving through a reopened base is a separate gap, so only the table is read.
    for (declaration, reopening) in [("base_record", "z_settings"), ("z_base", "a_settings")] {
        let app = App::new("");
        app.write(
            &format!("app/models/{declaration}.rb"),
            "class BaseRecord < ApplicationRecord\n  self.abstract_class = true\nend\n",
        );
        app.write(
            &format!("app/models/{reopening}.rb"),
            "class BaseRecord\n  self.abstract_class = false\nend\n",
        );
        app.write("app/models/credential.rb", "class Credential < BaseRecord\nend\n");
        assert_eq!(run_model(&app, "puts Credential.table_name"), "credentials\n", "{declaration} and {reopening}");
    }
}

#[test]
fn a_hook_declaration_after_an_unconditional_return_does_not_run() {
    let app = App::new("  include TokenEncryption");
    let hook = |guard: &str| format!(
        "module TokenEncryption\n  def self.included(base)\n    {guard}\n    base.encrypts :token\n  end\nend\n");
    app.write("app/models/concerns/token_encryption.rb", &hook("return"));
    let (ok, err, _) = app.emit("spinel", false);
    assert!(ok, "{err}");
    assert_eq!(run_model(&app, "puts Credential.table_name"), "credentials\n");

    // A conditional return can fall through, so the declaration is still checked.
    app.write("app/models/concerns/token_encryption.rb", &hook("return if base.name.nil?"));
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert!(err.contains("concerns/token_encryption.rb:4:5: error[unsupported]: encrypts "), "{err}");
}

#[test]
fn encryption_in_a_model_body_conditional_is_refused_at_its_line() {
    let wrappers = [
        ("  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    {call}\n  end", 3, 5),
        ("  unless ENV[\"SKIP_ENCRYPTION\"]\n    {call}\n  end", 3, 5),
        ("  case ENV[\"SKIP_ENCRYPTION\"]\n  when nil\n    {call}\n  end", 4, 5),
        ("  {call} if ENV[\"SKIP_ENCRYPTION\"].nil?", 2, 3),
    ];
    for call in ["encrypts :token", "self.encrypts :token", "Credential.encrypts :token"] {
        for (wrapper, line, column) in wrappers {
            let app = App::new(&wrapper.replace("{call}", call));
            for target in ["ruby", "spinel"] {
                let (ok, err, out) = app.emit(target, false);
                assert!(!ok && !out.exists(), "{call} in {wrapper} on {target}: {err}");
                let errors = encryption_errors(&err);
                assert_eq!(errors.len(), 1, "{err}");
                assert!(errors[0].contains(&format!("credential.rb:{line}:{column}: error[unsupported]")), "{err}");
                assert!(errors[0].contains("is not modelled, so its effect would be dropped from the output"), "{err}");
            }
        }
    }
    // The app's own `encrypts` keeps its admission inside a conditional too.
    let app = App::new("  def self.encrypts(*names)\n    names\n  end\n  if ENV[\"SKIP_ENCRYPTION\"].nil?\n    encrypts :token\n  end");
    let (ok, err, _) = app.emit("spinel", false);
    assert!(ok && encryption_errors(&err).is_empty(), "{err}");
}

#[test]
fn encryption_in_a_condition_scrutinee_or_guard_is_refused_at_its_line() {
    let wrappers = [
        ("  if {call}; nil; end", 2, 6),
        ("  nil if {call}", 2, 10),
        ("  unless {call}.nil?\n    nil\n  end", 2, 10),
        ("  case {call}\n  when nil then nil\n  end", 2, 8),
        ("  case ENV[\"SKIP_ENCRYPTION\"]\n  when {call} then nil\n  end", 3, 8),
        ("  case {call}\n  in nil then nil\n  else nil\n  end", 2, 8),
        ("  case ENV[\"SKIP_ENCRYPTION\"]\n  in nil if {call} then nil\n  else nil\n  end", 3, 13),
    ];
    for call in ["encrypts(:token)", "self.encrypts(:token)", "Credential.encrypts(:token)"] {
        for (wrapper, line, column) in wrappers {
            let app = App::new(&wrapper.replace("{call}", call));
            let (ok, err, out) = app.emit("spinel", false);
            assert!(!ok && !out.exists(), "{call} in {wrapper}: {err}");
            let errors = encryption_errors(&err);
            assert_eq!(errors.len(), 1, "{err}");
            assert!(errors[0].contains(&format!("credential.rb:{line}:{column}: error[unsupported]")), "{err}");
        }
    }
    // A lambda in the condition is never called, so nothing is encrypted.
    let app = App::new("  if ->(*) { encrypts(:token) }\n    nil\n  end");
    let (ok, err, _) = app.emit("spinel", false);
    assert!(ok && encryption_errors(&err).is_empty(), "{err}");
}

#[test]
fn a_hook_can_call_a_method_a_library_class_ancestor_extends() {
    let app = App::new("");
    app.write(
        "app/models/concerns/feature_methods.rb",
        "module FeatureMethods\n  def install_feature(name) = (@features ||= []) << name\n  def features = @features\nend\n",
    );
    app.write(
        "app/models/concerns/feature_hook.rb",
        "module FeatureHook\n  def self.included(base)\n    base.install_feature(:enabled)\n  end\nend\n",
    );
    app.write("app/models/base_record.rb", "class BaseRecord < ApplicationRecord\n  self.abstract_class = true\nend\n");
    // An intermediate class in a support file is indexed as a library class.
    app.write(
        "lib/registration.rb",
        "class Registration\nend\nclass MidRecord < BaseRecord\n  self.abstract_class = true\n  extend FeatureMethods\nend\n",
    );
    app.write(
        "app/models/credential.rb",
        "class Credential < MidRecord\n  self.table_name = \"credentials\"\n  include FeatureHook\nend\n",
    );
    assert_eq!(run_model(&app, "p Credential.features"), "[:enabled]\n");
}

#[test]
fn a_hook_declaration_after_a_conditional_that_always_returns_does_not_run() {
    let app = App::new("  include TokenEncryption");
    let hook = |other: &str| format!(
        "module TokenEncryption\n  def self.included(base)\n    if base.name.nil?\n      return\n    else\n      {other}\n    end\n    base.encrypts :token\n  end\nend\n");
    app.write("app/models/concerns/token_encryption.rb", &hook("return"));
    let (ok, err, _) = app.emit("spinel", false);
    assert!(ok, "{err}");
    assert_eq!(run_model(&app, "puts Credential.table_name"), "credentials\n");

    // One branch reaches the declaration, so it is still checked.
    app.write("app/models/concerns/token_encryption.rb", &hook("nil"));
    let (ok, err, out) = app.emit("spinel", false);
    assert!(!ok && !out.exists(), "{err}");
    assert!(err.contains("concerns/token_encryption.rb:8:5: error[unsupported]: encrypts "), "{err}");
}
