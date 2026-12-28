//! End-to-end CRuby tests for:
//! - `ActiveRecord::Transaction#after_rollback` (outer commit/rollback/exception,
//!   nested savepoint rollback/commit-then-outer-rollback, non-joinable wrapper)
//! - `ActiveRecord::Encryption.encryptor` (`encrypted?`, `encrypt`, `decrypt`)
//! - `ActionCable::Connection::TestCase#connect` accepting `env:`
//! - `ActiveRecord::Base.column_names` / `.columns` / `.columns_hash` preserving
//!   `ignored_columns` and falling back cleanly for dynamic `Class.new(ActiveRecord::Base)`
//! - PostgreSQL CRuby schema introspection (`SchemaCache#columns_hash`, `Base.column_names`,
//!   `Base.columns`, `Base.columns_hash`, `Base._rh_column_defaults`, `Connection#table_info_rows`,
//!   `Connection#check_constraints`, `Connection#insert`, `SchemaDumper#dump`) without SQLite
//!   `PRAGMA` / `sqlite_master` queries or `Db.active_db_pool` errors.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/pg_test_url.rs"]
mod pg_test_url;

use roundhouse::project::BuildTarget;
use std::process::Command;

const SQLITE_SCHEMA: &str = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "items", force: :cascade do |t|
    t.string "name", default: "draft", null: false
    t.string "secret"
    t.string "legacy"
    t.integer "count", default: 0, null: false
    t.boolean "active", default: false, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

const PG_SCHEMA_RB: &str = r#"
ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "items", force: :cascade do |t|
    t.string "name", limit: 60, default: "draft", null: false
    t.string "legacy"
    t.integer "count", default: 42
    t.boolean "active", default: false, null: false
    t.boolean "enabled", default: true
    t.decimal "score", precision: 10, scale: 2, default: "3.5"
    t.jsonb "payload", default: {}, null: false
    t.text "tags", default: [], array: true, null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
    t.check_constraint "count >= 0", name: "items_count_non_negative"
  end
end
"#;

const PG_DATABASE_YML: &str = r#"default: &default
  adapter: postgresql
  encoding: unicode

development:
  <<: *default
  database: wave1_dev

test:
  <<: *default
  database: wave1_test
"#;

const ITEM_RB: &str = r#"
class Item < ApplicationRecord
  encrypts :secret

  def self.ignored_columns
    ["legacy"]
  end
end
"#;

const PG_ITEM_RB: &str = r#"
class Item < ApplicationRecord
  def self.ignored_columns
    ["legacy"]
  end
end
"#;

const ENCRYPTION_INIT_RB: &str = r#"
ActiveRecord::Encryption.configure(
  primary_key: "p" * 32,
  deterministic_key: "d" * 32,
  key_derivation_salt: "s" * 32
)
"#;

const CABLE_CONNECTION_RB: &str = r#"
module ApplicationCable
  class Connection < ActionCable::Connection::Base
    identified_by :actor_id, :custom_header

    def connect
      self.actor_id = request.env["rack.actor_id"]
      self.custom_header = request.headers["X-Custom"]
    end
  end
end
"#;

const SQLITE_TEST_RB: &str = r#"
require "test_helper"

class CrubyWave1SqliteTest < ActiveSupport::TestCase
  test "current_transaction after_rollback semantics" do
    events = []
    conn = ActiveRecord::Base.connection

    ActiveRecord::Base.transaction do
      conn.current_transaction.after_commit { events << :c1 }
      conn.current_transaction.after_rollback { events << :r1 }
    end
    assert_equal [:c1], events

    events.clear
    ActiveRecord::Base.transaction do
      conn.current_transaction.after_commit { events << :c1 }
      conn.current_transaction.after_rollback { events << :r1 }
      conn.current_transaction.after_rollback { events << :r2 }
      raise ActiveRecord::Rollback
    end
    assert_equal [:r1, :r2], events

    events.clear
    assert_raises(RuntimeError) do
      ActiveRecord::Base.transaction do
        conn.current_transaction.after_rollback { events << :r_exc }
        raise "boom"
      end
    end
    assert_equal [:r_exc], events

    events.clear
    ActiveRecord::Base.transaction do
      conn.current_transaction.after_commit { events << :outer_c }
      conn.current_transaction.after_rollback { events << :outer_r }
      ActiveRecord::Base.transaction(requires_new: true) do
        conn.current_transaction.after_commit { events << :inner_c }
        conn.current_transaction.after_rollback { events << :inner_r }
        raise ActiveRecord::Rollback
      end
    end
    assert_equal [:inner_r, :outer_c], events

    events.clear
    ActiveRecord::Base.transaction do
      conn.current_transaction.after_rollback { events << :outer_r }
      ActiveRecord::Base.transaction(requires_new: true) do
        conn.current_transaction.after_rollback { events << :inner_r }
      end
      raise ActiveRecord::Rollback
    end
    assert_equal [:outer_r, :inner_r], events

    events.clear
    ActiveRecord::Base.transaction(joinable: false) do
      conn.current_transaction.after_rollback { events << :non_joinable_r }
      ActiveRecord::Base.transaction do
        conn.current_transaction.after_rollback { events << :nested_r }
        raise ActiveRecord::Rollback
      end
      raise ActiveRecord::Rollback
    end
    assert_equal [:nested_r], events

    events.clear
    assert_raises(RuntimeError) do
      ActiveRecord::Base.transaction do
        conn.current_transaction.after_commit { raise "post-commit-boom" }
        conn.current_transaction.after_rollback { events << :must_not_run }
      end
    end
    assert_equal [], events

    events.clear
    created = nil
    assert_raises(RuntimeError) do
      ActiveRecord::Base.transaction do
        created = Item.create!(name: "rolled-back")
        conn.current_transaction.after_rollback { raise "rollback-cb-boom" }
        raise ActiveRecord::Rollback
      end
    end
    refute created.persisted?
    assert_equal 0, Item.where(name: "rolled-back").count
  end

  test "ActiveRecord::Encryption.encryptor encrypted? and roundtrip" do
    enc = ActiveRecord::Encryption.encryptor
    ct = enc.encrypt("hello-secret")
    ct_opts = enc.encrypt("hello-opts", cipher_options: {})
    det = enc.encrypt("det-secret", deterministic: true)
    assert enc.encrypted?(ct)
    assert enc.encrypted?(ct_opts)
    assert enc.encrypted?(det)
    assert_equal "hello-secret", enc.decrypt(ct)
    assert_equal "hello-opts", enc.decrypt(ct_opts, cipher_options: {})
    assert_equal "det-secret", enc.decrypt(det, deterministic: true)
    refute enc.encrypted?("plain text")
    refute enc.encrypted?('{"p":"abc","h":{}}')
    refute enc.encrypted?("\xFF".dup.force_encoding("UTF-8"))
    refute enc.encrypted?('{"p":"a","h":{}}'.encode("UTF-16LE"))
    refute enc.encrypted?(nil)
    refute enc.encrypted?(42)
  end

  test "Base column introspection respects ignored_columns and dynamic subclasses" do
    refute_includes Item.column_names, "legacy"
    refute Item.columns_hash.key?("legacy")

    dyn = Class.new(ActiveRecord::Base)
    dyn.define_singleton_method(:table_name) { "items" }
    assert_includes dyn.column_names, "name"
    assert_includes dyn.column_names, "legacy"
    assert dyn.columns_hash.key?("name")
  end
end
"#;

const CABLE_TEST_RB: &str = r#"
require "test_helper"

class ApplicationCableConnectionEnvTest < ActionCable::Connection::TestCase
  test "connect accepts env keyword and forwards headers" do
    connect "/cable", env: { "rack.actor_id" => "u-42", "HTTP_X_CUSTOM" => "from-env" }, headers: { "X-Custom" => "from-header" }
    assert_equal "u-42", connection.actor_id
    assert_equal "from-header", connection.custom_header
  end
end
"#;

const PG_TEST_RB: &str = r#"
require "test_helper"
require "stringio"

class CrubyWave1PgTest < ActiveSupport::TestCase
  test "postgresql introspection defaults check constraints schema dumper and rollback" do
    conn = ActiveRecord::Base.connection
    assert conn.postgresql_adapter?
    assert Item.table_exists?

    refute_includes Item.column_names, "legacy"
    refute Item.columns_hash.key?("legacy")
    assert_equal :string, Item.columns_hash["name"].type
    assert_equal 60, Item.columns_hash["name"].limit
    assert_equal :jsonb, Item.columns_hash["payload"].type

    dyn = Class.new(ActiveRecord::Base)
    dyn.table_name = "items"
    assert_includes dyn.column_names, "legacy"
    assert_includes dyn.column_names, "name"
    dyn_rec = dyn.new
    assert_nil dyn_rec.id
    assert_equal "draft", dyn_rec.name
    assert_equal 42, dyn_rec.count
    assert_equal [], dyn_rec.tags
    dyn_rec.created_at = Time.now.utc
    dyn_rec.updated_at = Time.now.utc
    dyn_rec.save!
    assert dyn_rec.id.to_i > 0

    dyn_bare = Class.new(ActiveRecord::Base)
    dyn_bare.define_singleton_method(:table_name) { "items" }
    assert_includes dyn_bare.column_names, "legacy"
    assert_includes dyn_bare.column_names, "name"

    defs = Item._rh_column_defaults
    assert_equal "draft", defs["name"]
    assert_equal 42, defs["count"]
    assert_equal false, defs["active"]
    assert_equal true, defs["enabled"]
    assert_equal 3.5, defs["score"]
    assert_equal({}, defs["payload"])
    assert_equal [], defs["tags"]

    assert_equal "it's", ActiveRecord::Connection.parse_pg_column_default("'it''s'::character varying")
    assert_equal "-5", ActiveRecord::Connection.parse_pg_column_default("(-5)::integer")
    assert_equal "true", ActiveRecord::Connection.parse_pg_column_default("true::boolean")
    assert_equal "false", ActiveRecord::Connection.parse_pg_column_default("false::boolean")
    assert_nil ActiveRecord::Connection.parse_pg_column_default("nextval('items_id_seq'::regclass)")
    assert_nil ActiveRecord::Connection.parse_pg_column_default("NULL::character varying")

    # _rh_column_defaults must not query pg_catalog when the PG transaction is aborted.
    aborted_model = Class.new(ActiveRecord::Base)
    aborted_model.define_singleton_method(:table_name) { "items" }
    ActiveRecord::Base.transaction do
      assert_raises(StandardError) { conn.execute("SELECT * FROM nonexistent_table_for_abort_check") }
      assert_equal({}, aborted_model._rh_column_defaults)
      raise ActiveRecord::Rollback
    end

    checks = conn.check_constraints("items")
    assert_includes checks.map(&:name), "items_count_non_negative"

    conn.execute("ALTER TABLE items ADD COLUMN due_on date DEFAULT (CURRENT_DATE + 1)")
    io = StringIO.new
    ActiveRecord::SchemaDumper.dump(ActiveRecord::Base.connection_pool, io)
    dumped = io.string
    assert_includes dumped, 'create_table "items", force: :cascade do |t|'
    assert_includes dumped, 't.string "name", limit: 60, default: "draft", null: false'
    assert_includes dumped, 't.text "tags", default: [], null: false, array: true'
    assert_includes dumped, 't.date "due_on", default: -> { "(CURRENT_DATE + 1)" }'
    assert_includes dumped, 't.check_constraint'

    inserted_id = conn.insert("INSERT INTO items (name, created_at, updated_at) VALUES ('ok', NOW(), NOW())", nil, "id")
    assert inserted_id.to_i > 0

    events = []
    ActiveRecord::Base.transaction do
      conn.current_transaction.after_rollback { events << :rolled_back }
      raise ActiveRecord::Rollback
    end
    assert_equal [:rolled_back], events
  end
end
"#;

#[test]
fn cruby_after_rollback_encryptor_cable_env_and_dynamic_columns() {
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", SQLITE_SCHEMA)
            .write(
                "app/models/application_record.rb",
                "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
            )
            .write("app/models/item.rb", ITEM_RB)
            .write(
                "config/initializers/active_record_encryption.rb",
                ENCRYPTION_INIT_RB,
            )
            .write("app/channels/application_cable/connection.rb", CABLE_CONNECTION_RB)
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write(
                "test/test_helper.rb",
                "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
            )
            .write("test/models/cruby_wave1_sqlite_test.rb", SQLITE_TEST_RB)
            .write(
                "test/channels/application_cable_connection_env_test.rb",
                CABLE_TEST_RB,
            )
    };

    let errors = app().check_errors();
    assert!(errors.is_empty(), "unexpected check errors: {errors:#?}");
    app()
        .run_tests(&[
            "test/models/cruby_wave1_sqlite_test.rb",
            "test/channels/application_cable_connection_env_test.rb",
        ])
        .assert_passes();
}

#[test]
fn cruby_postgresql_introspection_defaults_dumper_and_rollback() {
    let Some(pg) = pg_test_url::pg_test_db("cruby_pg_wave1") else {
        return;
    };
    let app = emit_and_run::empty_app()
        .write("config/database.yml", PG_DATABASE_YML)
        .write("db/schema.rb", PG_SCHEMA_RB)
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/item.rb", PG_ITEM_RB)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "test/test_helper.rb",
            "require_relative \"../config/environment\"\nrequire \"rails/test_help\"\n",
        )
        .write("test/models/cruby_wave1_pg_test.rb", PG_TEST_RB);

    let (emitted, errors) = app.emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "unexpected emit errors: {errors:#?}");

    let out = Command::new("ruby")
        .arg("test/models/cruby_wave1_pg_test.rb")
        .current_dir(&emitted)
        .env("DATABASE_URL", &pg.url)
        .output()
        .expect("run emitted pg test");
    assert!(
        out.status.success(),
        "pg test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
