//! A migration taken back, and what the schema holds after it, as Rails 8.1.4.1 leaves them.

use super::emit_and_run::real_blog;

const SCRIPT: &str = r####"require "stringio"
require "./runtime/active_record_migration_cruby"
CONN = ActiveRecord::Base.connection
ActiveRecord::Migration.verbose = false

RESET = lambda do
  %w[owners_pets toys pets owners].each { |table| CONN.execute("DROP TABLE IF EXISTS #{table}") }
  CONN.execute("CREATE TABLE owners (id integer PRIMARY KEY, name varchar)")
  CONN.execute("CREATE TABLE pets (id integer PRIMARY KEY, name varchar NOT NULL, age integer, note varchar DEFAULT 'is NOT NULL, DEFAULT 1' NOT NULL)")
  CONN.execute("CREATE INDEX index_pets_on_name ON pets (name)")
  CONN.execute("CREATE TABLE toys (id integer PRIMARY KEY, owner_id integer)")
  CONN.execute("INSERT INTO pets (name, age) VALUES ('a', 1)")
end

STATE = lambda do
  %w[owners pets toys owners_pets].map do |table|
    [
      CONN.select_rows("SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('#{table}')"),
      CONN.select_rows("SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = '#{table}' ORDER BY name"),
      CONN.select_rows("SELECT \"table\", \"from\" FROM pragma_foreign_key_list('#{table}')"),
    ]
  end
end

def migration(&body) = Class.new(ActiveRecord::Migration[8.1]) { define_method(:change, &body) }

{
  "foreign key" => migration { add_foreign_key :toys, :owners },
  "default" => migration { change_column_default :pets, :age, from: nil, to: 4 },
  "null" => migration { change_column_null :pets, :age, false, 7 },
  "index name" => migration { rename_index :pets, "index_pets_on_name", "by_name" },
  "columns" => migration { remove_columns :owners, :name, type: :string },
  "join table" => migration { create_join_table :owners, :pets },
  "table" => migration { change_table(:pets) { |t| t.string :fur; t.rename :age, :years; t.index :fur } },
  "reverted" => migration { revert { add_column :toys, :size, :string } },
}.each do |name, klass|
  RESET.call
  CONN.execute("ALTER TABLE toys ADD COLUMN size varchar") if name == "reverted"
  before = STATE.call
  klass.new.migrate(:up)
  raise "#{name}: nothing changed" if STATE.call == before
  klass.new.migrate(:down)
  # SQLite writes `DEFAULT NULL` where there was none.
  after = STATE.call.map { |columns, *rest| [columns.map { |*column, default| [*column, default == "NULL" ? nil : default] }, *rest] }
  raise "#{name}: #{after.inspect}" unless after == before
end

[
  migration { change_column_default :pets, :age, 4 },
  migration { drop_table :toys },
  migration { remove_columns :pets, :age },
  migration { remove_foreign_key :toys, column: :owner_id },
].each do |klass|
  RESET.call
  begin
    klass.new.migrate(:down)
  rescue ActiveRecord::IrreversibleMigration
    next
  end
  raise "taken back without what it needs"
end

RESET.call
ran = []
both = migration do
  revert do
    reversible do |direction|
      direction.up { ran << :up }
      direction.down { ran << :down }
    end
  end
  up_only { ran << :up_only }
end
both.new.migrate(:up)
both.new.migrate(:down)
raise ran.inspect unless ran == [:down, :up_only, :up]

RESET.call
raise "before" unless CONN.select_all("SELECT * FROM pets").to_a[0].keys == %w[id name age note]
migration { change_column_null :pets, :note, true; add_column :pets, :fur, :string }.new.migrate(:up)
row = CONN.select_all("SELECT * FROM pets").to_a[0]
raise row.inspect unless row.keys == %w[id name age note fur] && row["note"] == "is NOT NULL, DEFAULT 1"
default = CONN.select_rows("SELECT \"notnull\", dflt_value FROM pragma_table_info('pets') WHERE name = 'note'")
raise default.inspect unless default == [[0, "'is NOT NULL, DEFAULT 1'"]]

RESET.call
CONN.add_index(:pets, [:name, :age], unique: true, name: "both", order: { name: :desc })
CONN.add_index(:pets, :age, order: :desc)
begin
  CONN.rename_index(:pets, "both", "index_pets_on_age")
  raise "two indexes of one name"
rescue ActiveRecord::StatementInvalid
  raise "the index is gone" unless CONN.indexes(:pets).any? { |index| index.name == "both" && index.unique }
end
dumped = StringIO.new.tap { |io| ActiveRecord::SchemaDumper.dump(ActiveRecord::Base.connection_pool, io) }.string
[
  %q(t.index ["name", "age"], name: "both", unique: true, order: { name: :desc }),
  %q(t.index ["age"], name: "index_pets_on_age", order: :desc),
].each { |line| raise "missing #{line}:\n#{dumped}" unless dumped.include?(line) }
%w[toys pets owners].each { |table| CONN.drop_table(table) }
ActiveRecord::Tasks::DatabaseTasks.load_ruby_schema(dumped)
loaded = CONN.indexes(:pets).to_h { |index| [index.name, index.orders] }
raise loaded.inspect unless loaded["both"] == { "name" => :desc } && loaded["index_pets_on_age"] == :desc
puts "REVERSED_OK"
"####;

#[test]
fn a_migration_is_taken_back_as_rails_does() {
    let run = real_blog().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("REVERSED_OK"), "{}", run.stdout);
}
