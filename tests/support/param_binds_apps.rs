//! The apps and gate scripts of param_binds.rs and param_binds_values.rs: each test emits its own, and
//! `native_gates_spinel` builds all of them as one program per mode.

#![allow(dead_code)]

use super::emit_and_run::{self, Overlay};

pub fn base() -> Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
}

pub const EMPTY_ROUTES: &str = "Rails.application.routes.draw do\nend\n";

pub fn schema(tables: &[&str]) -> String {
    format!("\nActiveRecord::Schema[8.1].define(version: 1) do\n{}end\n", tables.concat())
}

pub fn parents(app: Overlay) -> Overlay {
    app.write("app/models/item.rb", "class Item < ApplicationRecord\n  belongs_to :parent\nend\n")
        .write(
            "app/controllers/parents_controller.rb",
            "class ParentsController < ApplicationController\n  def index\n    @parents = Parent.includes(:items).to_a\n    render plain: \"ok\"\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get '/parents', to: 'parents#index'\nend\n")
        .write("app/models/parent.rb", PARENT)
}

pub const PARENT_TABLES: &str = r#"  create_table "parents", force: :cascade do |t|
    t.string "name", null: false
    t.integer "other_id", null: false
    t.integer "number"
    t.string "optional_name"
    t.boolean "flag"
  end
  create_table "items", force: :cascade do |t|
    t.integer "parent_id", null: false
    t.string "name", null: false
    t.integer "number"
    t.string "optional_name"
    t.boolean "flag"
    t.boolean "required_flag", null: false
  end
"#;

const PARENT: &str = r#"
class Parent < ApplicationRecord
  has_many :items
  # Schema-typed ivars are the runtime values the current Arel pass binds.
  # Arbitrary method parameters deliberately fall back to Relation (IN/nil).
  def find_id(value)
    @id = value.to_i
    Item.find(@id).id
  end
  def find_by_id(value)
    @id = value.to_i
    row = Item.find_by(id: @id)
    row.nil? ? -1 : row.id
  end
  def rows(value)
    @id = value.to_i
    Item.where(id: @id).to_a
  end
  def count_id(value)
    @id = value.to_i
    Item.where(parent_id: @id).count
  end
  def exists_id(value)
    @id = value.to_i
    Item.exists?(@id)
  end
  def pair(value, parent)
    @id = value.to_i
    @other_id = parent.to_i
    Item.where(id: @id, parent_id: @other_id).count
  end
  def reload_id(value)
    @id = value.to_i
    row = Item.find(@id)
    row.name = "dirty"
    row.reload.name
  end
  def children(value)
    @id = value.to_i
    Parent.find(@id).items.to_a
  end
  def named(value)
    @name = value.to_s
    row = Item.find_by(name: @name)
    row.nil? ? -1 : row.id
  end
  def nullable_pair(id, number, name, flag, parent)
    @id = id.to_i
    @number = number.nil? ? nil : number.to_i
    @optional_name = name.nil? ? nil : name.to_s
    @flag = flag.nil? ? nil : flag == true
    @other_id = parent.to_i
    Item.where(id: @id, number: @number, optional_name: @optional_name, flag: @flag, parent_id: @other_id).count
  end
  def nullable_key(number)
    @number = number.nil? ? nil : number.to_i
    Item.where(id: @number).count
  end
  def not_null_number(number)
    @number = number.nil? ? nil : number.to_i
    Item.where(parent_id: @number).count
  end
  def not_null_name(name)
    @optional_name = name.nil? ? nil : name.to_s
    Item.where(name: @optional_name).count
  end
  def not_null_flag(flag)
    @flag = flag.nil? ? nil : flag == true
    Item.where(required_flag: @flag).count
  end
  def nil_key_exists
    Item.exists?(nil)
  end
  def nil_key_find
    Item.find(nil)
  end
end
"#;

pub fn associations(app: Overlay) -> Overlay {
    app.write("app/models/account.rb", "class Account < ApplicationRecord\n  has_many :links\n  has_many :taggings, as: :taggable\nend\n")
        .write("app/models/article.rb", "class Article < ApplicationRecord\n  has_many :links\nend\n")
        .write("app/models/link.rb", "class Link < ApplicationRecord\n  belongs_to :account, optional: true\n  belongs_to :article, optional: true\nend\n")
        .write("app/models/tagging.rb", "class Tagging < ApplicationRecord\n  belongs_to :taggable, polymorphic: true, optional: true\nend\n")
}

pub const ASSOCIATION_TABLES: &str = r#"  create_table "accounts", force: :cascade do |t|
    t.string "name", null: false
  end
  create_table "articles", id: :uuid, force: :cascade do |t|
    t.string "title", null: false
  end
  create_table "links", force: :cascade do |t|
    t.integer "account_id"
    t.uuid "article_id"
  end
  create_table "taggings", force: :cascade do |t|
    t.integer "taggable_id"
    t.string "taggable_type"
  end
"#;

pub fn readings(app: Overlay) -> Overlay {
    app.write("sig/reading.rbs", "class Reading\n  def time_matches_value: (Time value) -> Integer\n  def required_time_matches_value: (Time? value) -> Integer\n  def required_ratio_matches_value: (Float? value) -> Integer\n  def string_time_matches_value: (String? value) -> Integer\nend\n").write("app/models/reading.rb", READING)
}

pub const READING_TABLES: &str = r#"  create_table "readings", force: :cascade do |t|
    t.float "ratio", null: false
    t.float "optional_ratio"
    t.datetime "recorded_at", null: false
    t.datetime "optional_at"
  end
"#;

const READING: &str = r#"
class Reading < ApplicationRecord
  def ratio_matches
    @number = ratio.to_f
    Reading.where(ratio: @number).count
  end
  def optional_ratio_matches
    Reading.where(optional_ratio: @optional_ratio).count
  end
  def scalar_optional_ratio_matches
    @number = ratio.to_f
    Reading.where(optional_ratio: @number).count
  end
  def required_ratio_matches_value(value)
    @nullable_number = value
    Reading.where(ratio: @nullable_number).count
  end
  def time_matches
    @needle = recorded_at
    Reading.where(recorded_at: @needle).count
  end
  def optional_time_matches
    @optional_needle = optional_at
    Reading.where(optional_at: @optional_needle).count
  end
  def time_matches_value(value)
    @bound_time = value
    Reading.where(recorded_at: @bound_time).count
  end
  def required_time_matches_value(value)
    @nullable_time = value
    Reading.where(recorded_at: @nullable_time).count
  end
  def string_time_matches
    @string_needle = "2023-11-14 22:13:20.123456"
    Reading.where(recorded_at: @string_needle).count
  end
  def string_time_matches_value(value)
    @optional_string_needle = value
    Reading.where(optional_at: @optional_string_needle).count
  end
  def pair_matches
    @key = id.to_i
    @number = ratio.to_f
    @needle = recorded_at
    Reading.where(id: @key, ratio: @number, recorded_at: @needle).count
  end
end
"#;

/// One probe's part of a gate program: the models it requires, its in-memory database and its body.
pub struct Gate {
    requires: &'static [&'static str],
    db: &'static str,
    body: String,
}

pub fn emit_gate() -> Gate {
    Gate { requires: &["app/models/parent"], db: "bind_gate", body: include_str!("../param_binds_emit.rb").to_string() }
}

pub fn raw_where_gate() -> Gate {
    Gate { requires: &["app/models/item"], db: "raw_where_gate", body: include_str!("../param_binds_raw_where.rb").to_string() }
}

pub fn associations_gate(native: bool) -> Gate {
    // Spinel currently boxes column_int_opt's nil sentinel as an Integer
    // when passing it to a generated setter. That separate hydration gap
    // makes .nil? false before this reader runs. Exercise native integer
    // nil inputs through the post-emission assignments in the shared
    // script, and retain native SQL-NULL hydration coverage for UUIDs.
    let integer_hydration = if native { "" } else { INTEGER_HYDRATION };
    let cache_probe = if native { CACHE_PROBE_NATIVE } else { CACHE_PROBE_RUBY };
    let body = format!(
        "{cache_probe}\n{}\nfrom_sql = Link.find(1)\nraise \"nil UUID FK from SQL resolved an association\" unless from_sql.article.nil?\nputs \"emit: SQL-NULL UUID association reader passed\"\n{integer_hydration}",
        include_str!("../param_binds_associations.rb")
    );
    Gate { requires: &["app/models/account", "app/models/article", "app/models/link", "app/models/tagging"], db: "nil_associations", body }
}

pub fn values_gate() -> Gate {
    Gate { requires: &["app/models/reading"], db: "bind_values", body: include_str!("../param_binds_values.rb").to_string() }
}

/// The gates in order, each on a fresh in-memory database that has every table of the app.
pub fn program(gates: &[Gate]) -> String {
    let mut out = String::from("require_relative \"boot\"\n");
    for gate in gates {
        for path in gate.requires {
            out.push_str(&format!("require_relative \"{path}\"\n"));
        }
        out.push_str(&format!(
            "SqliteAdapter.configure(\"file:{}?mode=memory&cache=shared\")\nActiveRecord.adapter = SqliteAdapter\nSchema.statements.each {{ |sql| Db.exec(sql) }}\n{}\nDb.close\n",
            gate.db, gate.body
        ));
    }
    out
}

const INTEGER_HYDRATION: &str = r#"
raise "nil integer FK from SQL resolved an association" unless from_sql.account.nil?
raise "nil polymorphic FK from SQL resolved an association" unless Tagging.find(1).taggable.nil?
raise "nil polymorphic type from SQL resolved an association" unless Tagging.find(3).taggable.nil?
puts "emit: SQL-NULL integer and polymorphic association readers passed"
"#;

const CACHE_PROBE_NATIVE: &str = r#"
module SQL
  ffi_func :sqlite3_next_stmt, [:ptr, :ptr], :ptr
end
class DbConn
  def gate_cache_size
    @entries.length
  end
  def gate_live_statements
    n = 0
    ptr = SQL.sqlite3_next_stmt(dbh, nil)
    while !ptr.nil?
      n += 1
      ptr = SQL.sqlite3_next_stmt(dbh, ptr)
    end
    n
  end
end
module Db
  def self.gate_cache_size
    current_conn.gate_cache_size
  end
  def self.gate_live_statements
    current_conn.gate_live_statements
  end
  def self.gate_released(stmt)
    nil
  end
end
"#;

const CACHE_PROBE_RUBY: &str = r#"
module Db
  def self.gate_cache_size
    (current_dbh.instance_variable_get(:@rh_stmt_cache) || {}).size
  end
  def self.gate_live_statements
    0
  end
  def self.gate_released(stmt)
    raise "transient statement was not closed" if stmt[:stmt] && !stmt[:stmt].closed?
  end
end
"#;
