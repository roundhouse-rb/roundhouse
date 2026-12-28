//! End-to-end tests for Wave 3 fixes:
//! - `delegate(*Config.defaults.keys, to: :config)` where `defaults` constructs an
//!   `ActiveSupport::OrderedOptions` subclass in a local, assigns keys, and returns it
//!   (ViewComponent 4.25's `ViewComponent::Config.defaults`), keeping constructor keyword
//!   arguments modeled on subclasses.
//! - `add_check_constraint` / `t.check_constraint` with `validate: false` (emits `NOT VALID`
//!   on PostgreSQL DDL and enforces new rows on both SQLite and PostgreSQL).
//! - `encrypts :col, *CONSTANT_ARRAY` splatting a literal/composed constant array of symbols
//!   defined earlier on the model.
//! - Non-ActiveRecord classes (e.g. test inner classes) that `include AASM` replay `aasm do`
//!   on the Ruby target.
//! - `ActiveSupport.on_load(:active_record) { extend ... }` pure mixin hooks do not poison
//!   `configured_superclass::replay` when unrelated classes define `extend`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/pg_test_url.rs"]
mod pg_test_url;
#[path = "support/scratch.rs"]
mod scratch;

use roundhouse::project::BuildTarget;
use std::process::Command;

const CONFIG_CLASS_RB: &str = r#"
module UiKit
  class Config
    class Options < ActiveSupport::OrderedOptions
      def initialize(namespace, allowed_keys, default: nil)
        super(default)
        @namespace = namespace
        @allowed_keys = allowed_keys
      end
    end

    class << self
      def defaults
        options = Options.new(
          "config.uikit",
          %i[generate previews instrumentation_enabled]
        )
        options.generate = default_generate_options
        options.previews = { enabled: false }
        options.instrumentation_enabled = false
        options
      end

      def default_generate_options
        { path: "app/components" }
      end

      def current
        @current ||= defaults
      end
    end
  end

  class BaseComponent
    class << self
      delegate(*UiKit::Config.defaults.keys, to: :config)

      def config
        UiKit::Config.current
      end
    end

    def initialize
    end
  end

  class BadgeComponent < BaseComponent
    attr_reader :label, :tone

    def initialize(label:, tone: :neutral)
      @label = label
      @tone = tone
    end
  end

  class BadgeCaller
    def self.make
      BadgeComponent.new(label: "Ready", tone: :ok)
    end
  end
end
"#;

const SCHEMA_WITH_UNVALIDATED_CHECK: &str = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "profiles", force: :cascade do |t|
    t.string "legal_name"
    t.string "city"
    t.string "state"
    t.integer "rank", default: 1, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  add_check_constraint "profiles", "rank >= 1", name: "profiles_rank_positive", validate: false
end
"#;

const PROFILE_MODEL_RB: &str = r#"
class Profile < ApplicationRecord
  ADDRESS_FIELDS = %i[city state].freeze
  encrypts :legal_name, *ADDRESS_FIELDS
end
"#;

const ENCRYPTION_INIT_RB: &str = r#"
ActiveRecord::Encryption.configure(
  primary_key: "p" * 32,
  deterministic_key: "d" * 32,
  key_derivation_salt: "s" * 32
)
"#;

const WAVE3_SQLITE_TEST_RB: &str = r#"
require "test_helper"

class Wave3SqliteTest < ActiveSupport::TestCase
  test "ordered options subclass delegate splat preserves constructor keyword arguments" do
    badge = UiKit::BadgeCaller.make
    assert_equal "Ready", badge.label
    assert_equal :ok, badge.tone
    assert_equal false, UiKit::BaseComponent.instrumentation_enabled
  end

  test "encrypts with splatted constant array encrypts all listed columns" do
    p = Profile.create!(legal_name: "Acme Ltd", city: "Curitiba", state: "PR", rank: 2)
    reloaded = Profile.find(p.id)
    assert_equal "Acme Ltd", reloaded.legal_name
    assert_equal "Curitiba", reloaded.city
    assert_equal "PR", reloaded.state

    raw = ActiveRecord::Base.connection.select_one("SELECT legal_name, city, state FROM profiles WHERE id = #{p.id}")
    refute_equal "Acme Ltd", raw["legal_name"]
    refute_equal "Curitiba", raw["city"]
    refute_equal "PR", raw["state"]
  end

  test "unvalidated check constraint still enforces new inserts" do
    assert_raises(ActiveRecord::StatementInvalid) do
      Profile.create!(legal_name: "Bad", rank: 0)
    end
  end
end
"#;

#[test]
fn wave3_ordered_options_delegate_splat_encrypts_const_splat_and_check_validate_false() {
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", SCHEMA_WITH_UNVALIDATED_CHECK)
            .write(
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
            )
            .write("app/models/profile.rb", PROFILE_MODEL_RB)
            .write("app/models/ui_kit.rb", CONFIG_CLASS_RB)
            .write("config/initializers/encryption.rb", ENCRYPTION_INIT_RB)
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write(
                "test/test_helper.rb",
                "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
            )
            .write("test/models/wave3_sqlite_test.rb", WAVE3_SQLITE_TEST_RB)
    };

    let (emitted, errors) = app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");

    let caller = std::fs::read_to_string(emitted.join("app/models/ui_kit/badge_caller.rb"))
        .expect("emitted badge_caller.rb");
    assert!(
        caller.contains("BadgeComponent.new(label: \"Ready\", tone: :ok)"),
        "expected clean constructor kwargs call:\n{caller}"
    );
    assert!(
        !caller.contains("constructor keyword arguments not supported"),
        "constructor kwargs should not be stubbed:\n{caller}"
    );

    app()
        .run_tests(&["test/models/wave3_sqlite_test.rb"])
        .assert_passes();
}

#[test]
fn wave3_pg_check_constraint_validate_false_emits_not_valid() {
    let pg_database_yml = "default: &default\n  adapter: postgresql\n  encoding: unicode\ntest:\n  <<: *default\n  database: wave3_pg_test\n";
    let (emitted, errors) = emit_and_run::empty_app()
        .write("config/database.yml", pg_database_yml)
        .write("db/schema.rb", SCHEMA_WITH_UNVALIDATED_CHECK)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/profile.rb", "class Profile < ApplicationRecord\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "test/test_helper.rb",
            "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
        )
        .write(
            "test/models/wave3_pg_check_test.rb",
            "require \"test_helper\"\nclass Wave3PgCheckTest < ActiveSupport::TestCase\n  test \"enforces not-valid check constraint on new rows\" do\n    p = Profile.create!(legal_name: \"Good\", rank: 3)\n    assert_equal 3, p.rank\n    assert_raises(ActiveRecord::StatementInvalid) { Profile.create!(legal_name: \"Bad\", rank: 0) }\n  end\nend\n",
        )
        .emit(BuildTarget::Ruby);

    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");
    let schema = std::fs::read_to_string(emitted.join("config/schema.rb")).expect("config/schema.rb");
    assert!(
        schema.contains("NOT VALID"),
        "expected NOT VALID in PG schema DDL:\n{schema}"
    );

    let Some(pg) = pg_test_url::pg_test_db("wave3_pg_check") else {
        return;
    };
    let out = Command::new("ruby")
        .arg("test/models/wave3_pg_check_test.rb")
        .current_dir(&emitted)
        .env("DATABASE_URL", &pg.url)
        .output()
        .expect("run pg check test");
    assert!(
        out.status.success(),
        "pg check test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wave3_non_ar_class_including_aasm_replays_aasm_block() {
    let aasm_stub = r#"
module AASM
  def self.included(base)
    base.extend(ClassMethods)
  end

  module ClassMethods
    def aasm(*_args, &block)
      @aasm_defined = true
      define_method(:draft?) { true }
    end

    def aasm_defined?
      @aasm_defined == true
    end
  end
end
"#;
    let machine_setup_rb = r#"
module MachineSetup
  def prepare_machine
    @prepared_state = :draft
  end

  def prepared_state
    @prepared_state || raise("machine not prepared")
  end
end
"#;
    let test_rb = r#"
require "test_helper"

class StateMachineSpecTest < ActiveSupport::TestCase
  class CycleBox
    include AASM
    extend MachineSetup

    prepare_machine

    aasm(prepared_state) do
      state :draft, initial: true
    end

    HAS_DRAFT = method_defined?(:draft?)
  end

  test "replays aasm block in source order after extension setup and before dependent constants" do
    assert CycleBox.aasm_defined?
    assert_equal true, CycleBox::HAS_DRAFT
  end
end
"#;
    let (emitted, errors) = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA_WITH_UNVALIDATED_CHECK)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/machine_setup.rb", machine_setup_rb)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "test/test_helper.rb",
            "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
        )
        .write("test/models/state_machine_spec_test.rb", test_rb)
        .emit(BuildTarget::Ruby);

    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");
    let emitted_test =
        std::fs::read_to_string(emitted.join("test/models/state_machine_spec_test.rb"))
            .expect("emitted state_machine_spec_test.rb");
    let ext_pos = emitted_test.find("extend MachineSetup").expect("extend MachineSetup replayed");
    let prep_pos = emitted_test.find("prepare_machine").expect("prepare_machine replayed");
    let aasm_pos = emitted_test.find("aasm(").expect("aasm replayed");
    let const_pos = emitted_test.find("HAS_DRAFT =").expect("HAS_DRAFT emitted");
    assert!(
        ext_pos < prep_pos && prep_pos < aasm_pos && aasm_pos < const_pos,
        "expected `extend MachineSetup` -> `prepare_machine` -> `aasm` -> `HAS_DRAFT =` in source order:\n{emitted_test}"
    );
    assert_eq!(
        emitted_test.matches("prepare_machine").count(),
        1,
        "prepare_machine must not be replayed twice:\n{emitted_test}"
    );
    assert_eq!(
        emitted_test.matches("aasm(").count(),
        1,
        "aasm must not be replayed twice:\n{emitted_test}"
    );
    // Simulate the `aasm` gem being loaded at boot (as Bundler loads it in Ruby).
    std::fs::write(emitted.join("aasm_gem.rb"), aasm_stub).expect("write aasm_gem.rb");
    let out = Command::new("ruby")
        .args(["-I.", "-Itest", "-raasm_gem", "test/models/state_machine_spec_test.rb"])
        .current_dir(&emitted)
        .output()
        .expect("run state_machine_spec_test.rb");
    assert!(
        out.status.success(),
        "state_machine_spec_test.rb failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn wave3_class_side_delegate_preserves_class_call_arity_and_guards_options_subclasses() {
    let class_side_rb = r#"
class RegistryBox
  class << self
    delegate :fetch, to: :store

    def store
      { "key" => "value" }
    end

    def lookup
      fetch("key")
    end
  end

  def fetch
    :instance_zero_arg
  end
end
"#;
    let guarded_options_rb = r#"
module GuardedOpts
  class SeededParent < ActiveSupport::OrderedOptions
    def initialize
      super
      self[:seed] = true
    end
  end

  class SeededChild < SeededParent
  end

  class RemappedOptions < ActiveSupport::OrderedOptions
    def feature=(v)
      self[:enabled] = v
    end
  end

  class CustomNewOptions < ActiveSupport::OrderedOptions
    def self.new(*args)
      obj = super
      obj[:seed] = true
      obj
    end
  end

  class CustomKeysOptions < ActiveSupport::OrderedOptions
    def keys
      [:selected]
    end
  end

  class SeededHolder
    class << self
      def defaults
        o = SeededChild.new
        o.added = 1
        o
      end

      delegate(*GuardedOpts::SeededHolder.defaults.keys, to: :defaults)
    end
  end

  class RemappedHolder
    class << self
      def defaults
        o = RemappedOptions.new
        o.feature = true
        o
      end

      delegate(*GuardedOpts::RemappedHolder.defaults.keys, to: :defaults)
    end
  end

  class CustomNewHolder
    class << self
      def defaults
        o = CustomNewOptions.new
        o.added = 1
        o
      end

      delegate(*GuardedOpts::CustomNewHolder.defaults.keys, to: :defaults)
    end
  end

  class CustomKeysHolder
    class << self
      def defaults
        o = CustomKeysOptions.new
        o.added = 1
        o
      end

      delegate(*GuardedOpts::CustomKeysHolder.defaults.keys, to: :defaults)
    end
  end
end
"#;
    let test_rb = r#"
require "test_helper"

class ClassSideDelegateTest < ActiveSupport::TestCase
  test "class-side delegate preserves class-side argument arity independently of instance methods" do
    assert_equal "value", RegistryBox.lookup
    assert_equal :instance_zero_arg, RegistryBox.new.fetch
  end
end
"#;
    let registry_app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", SCHEMA_WITH_UNVALIDATED_CHECK)
            .write(
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
            )
            .write("app/models/registry_box.rb", class_side_rb)
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write(
                "test/test_helper.rb",
                "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
            )
            .write("test/models/class_side_delegate_test.rb", test_rb)
    };
    let (emitted, errors) = registry_app().emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");
    let registry_emitted =
        std::fs::read_to_string(emitted.join("app/models/registry_box.rb")).expect("registry_box.rb");
    assert!(
        registry_emitted.contains("def self.fetch(__delegate_arg0)"),
        "expected class-side forwarder with 1 arg:\n{registry_emitted}"
    );
    registry_app()
        .run_tests(&["test/models/class_side_delegate_test.rb"])
        .assert_passes();

    let (guarded_emitted, _) = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA_WITH_UNVALIDATED_CHECK)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/guarded_opts.rb", guarded_options_rb)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .emit(BuildTarget::Ruby);
    let seeded_emitted =
        std::fs::read_to_string(guarded_emitted.join("app/models/guarded_opts/seeded_holder.rb"))
            .expect("seeded_holder.rb");
    assert!(
        !seeded_emitted.contains("def self.added"),
        "inherited initialize adding :seed must prevent partial splat expansion:\n{seeded_emitted}"
    );
    let remapped_emitted =
        std::fs::read_to_string(guarded_emitted.join("app/models/guarded_opts/remapped_holder.rb"))
            .expect("remapped_holder.rb");
    assert!(
        !remapped_emitted.contains("def self.feature"),
        "overridden setter feature= must prevent wrong-key splat expansion:\n{remapped_emitted}"
    );
    let custom_new_emitted =
        std::fs::read_to_string(guarded_emitted.join("app/models/guarded_opts/custom_new_holder.rb"))
            .expect("custom_new_holder.rb");
    assert!(
        !custom_new_emitted.contains("def self.added"),
        "overridden self.new must prevent partial splat expansion:\n{custom_new_emitted}"
    );
    let custom_keys_emitted =
        std::fs::read_to_string(guarded_emitted.join("app/models/guarded_opts/custom_keys_holder.rb"))
            .expect("custom_keys_holder.rb");
    assert!(
        !custom_keys_emitted.contains("def self.added"),
        "overridden keys must prevent wrong splat expansion:\n{custom_keys_emitted}"
    );
}

#[test]
fn wave3_validate_check_constraint_migration_marks_constraint_validated() {
    let pg_database_yml = "default: &default\n  adapter: postgresql\n  encoding: unicode\ntest:\n  <<: *default\n  database: wave3_pg_validate_test\n";
    let mig1 = r#"
class CreateItems < ActiveRecord::Migration[8.1]
  def change
    create_table :items do |t|
      t.integer :amount, null: false
    end
    add_check_constraint :items, "amount > 0", name: "items_amount_positive", validate: false
  end
end
"#;
    let mig2 = r#"
class ValidateItemsAmount < ActiveRecord::Migration[8.1]
  def change
    validate_check_constraint :items, name: "items_amount_positive"
  end
end
"#;
    let (emitted, errors) = emit_and_run::empty_app()
        .write("config/database.yml", pg_database_yml)
        .write("db/migrate/20260101000001_create_items.rb", mig1)
        .write("db/migrate/20260101000002_validate_items_amount.rb", mig2)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/item.rb", "class Item < ApplicationRecord\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .emit(BuildTarget::Ruby);

    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");
    let schema = std::fs::read_to_string(emitted.join("config/schema.rb")).expect("config/schema.rb");
    assert!(
        schema.contains("items_amount_positive"),
        "expected check constraint in PG DDL:\n{schema}"
    );
    assert!(
        !schema.contains("NOT VALID"),
        "expected validate_check_constraint to clear NOT VALID:\n{schema}"
    );

    // Also verify `validate_check_constraint ..., expression:` and generic `validate_constraint`.
    let mut folded_expr = roundhouse::schema::Schema::default();
    let mig_expr_add = "class AddExprCheck < ActiveRecord::Migration[8.1]\n  def change\n    create_table :items do |t|\n      t.integer :amount, null: false\n    end\n    add_check_constraint :items, \"amount > 0\", validate: false\n    add_check_constraint :items, \"amount < 100\", name: \"items_amount_cap\", validate: false\n  end\nend\n";
    let mig_expr_val = "class ValidateExprCheck < ActiveRecord::Migration[8.1]\n  def change\n    validate_check_constraint :items, expression: \"amount > 0\"\n    validate_constraint :items, :items_amount_cap\n  end\nend\n";
    roundhouse::ingest::ingest_migration(mig_expr_add.as_bytes(), "db/migrate/20260101000001_add.rb", &mut folded_expr).expect("fold add");
    roundhouse::ingest::ingest_migration(mig_expr_val.as_bytes(), "db/migrate/20260101000002_val.rb", &mut folded_expr).expect("fold val");
    let tbl = folded_expr.tables.get(&roundhouse::ident::Symbol::from("items")).expect("items");
    assert!(
        tbl.check_constraints.iter().all(|c| c.validated),
        "expected both expression: and validate_constraint checks to be validated: {:#?}",
        tbl.check_constraints
    );

    // Unknown constraint target must be rejected rather than silently ignored.
    let mut folded = roundhouse::schema::Schema::default();
    roundhouse::ingest::ingest_migration(mig1.as_bytes(), "db/migrate/20260101000001_create_items.rb", &mut folded)
        .expect("fold create_items");
    let bad_validate = "class BadValidate < ActiveRecord::Migration[8.1]\n  def change\n    validate_check_constraint :items, name: \"no_such_check\"\n  end\nend\n";
    assert!(
        roundhouse::ingest::ingest_migration(bad_validate.as_bytes(), "db/migrate/20260101000003_bad.rb", &mut folded)
            .is_err(),
        "expected validate_check_constraint for missing constraint to return an error"
    );
}

#[test]
fn wave3_encrypts_const_splat_declines_mutated_aliased_opassign_conditional_and_rooted_consts() {
    let schema = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "records", force: :cascade do |t|
    t.string "city"
    t.string "state"
  end
end
"#;
    let check_claimed = |model_rb: &str| -> bool {
        let dir = scratch::dir("wave3-encrypts");
        std::fs::create_dir_all(dir.join("db")).unwrap();
        std::fs::create_dir_all(dir.join("app/models")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("db/schema.rb"), schema).unwrap();
        std::fs::write(
            dir.join("app/models/application_record.rb"),
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .unwrap();
        std::fs::write(dir.join("app/models/record.rb"), model_rb).unwrap();
        std::fs::write(dir.join("config/routes.rb"), "Rails.application.routes.draw do\nend\n").unwrap();
        let app = roundhouse::ingest::ingest_app(&dir).expect("ingest");
        let _ = std::fs::remove_dir_all(&dir);
        let model = app.models.iter().find(|m| m.name.0.as_str() == "Record").expect("Record");
        !roundhouse::lower::encrypts::encrypts_decls(model).is_empty()
    };

    // Rooted top-level ::FIELDS must NOT resolve to model-local FIELDS.
    assert!(!check_claimed(
        "FIELDS = [:state]\nclass Record < ApplicationRecord\n  FIELDS = [:city]\n  encrypts *::FIELDS\nend\n"
    ));
    // Rooted model-qualified ::Record::FIELDS IS owned by Record.
    assert!(check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city].freeze\n  encrypts *::Record::FIELDS\nend\n"
    ));
    // Mutating alias A must invalidate B = A.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  A = [:city]\n  B = A\n  A.push(:state)\n  encrypts *B\nend\n"
    ));
    // Independent copy B = [*A] stays valid when A is mutated.
    assert!(check_claimed(
        "class Record < ApplicationRecord\n  A = [:city]\n  B = [*A]\n  A.push(:state)\n  encrypts *B\nend\n"
    ));
    // Compound assignment OpAssign invalidates FIELDS.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city]\n  FIELDS += [:state]\n  encrypts *FIELDS\nend\n"
    ));
    // Non-bang mutator `append` invalidates FIELDS.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city]\n  FIELDS.append(:state)\n  encrypts *FIELDS\nend\n"
    ));
    // Conditional mutation invalidates FIELDS.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city]\n  FIELDS.push(:state) if ENV[\"EXTRA\"] == \"1\"\n  encrypts *FIELDS\nend\n"
    ));
    // MultiAssign targeting a tracked constant invalidates FIELDS.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city]\n  FIELDS, UNUSED = [:state], nil\n  encrypts *FIELDS\nend\n"
    ));
    // Frozen array containing mutable strings is invalidated on unmodeled mutation.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [\"city\"].freeze\n  FIELDS.first.replace(\"state\")\n  encrypts *FIELDS\nend\n"
    ));
    // Unmodeled bare helper call invalidates non-frozen tracked arrays.
    assert!(!check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = [:city]\n  add_state\n  encrypts *FIELDS\nend\n"
    ));
    // Frozen symbol-only array survives intervening class-body calls.
    assert!(check_claimed(
        "class Record < ApplicationRecord\n  FIELDS = %i[city state].freeze\n  validates :city, presence: true\n  encrypts *FIELDS\nend\n"
    ));
}

