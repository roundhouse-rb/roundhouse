//! `Model.insert_all(rows)` answers Rails' `ActiveRecord::Result` of the inserted rows' ids, with none for a row a
//! unique key skips. The expected values are ActiveRecord 8.1.4.1's. Shared by the Spinel lane; the Ruby half is
//! `emit_and_run::upsert::inlined_insert_all_forms_run`.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "create_table \"comments\", force: :cascade do |t|\n",
            "create_table \"keystores\", force: :cascade do |t|\n    t.string \"key\", null: false\n    t.bigint \"value\"\n    t.index [\"key\"], name: \"index_keystores_on_key\", unique: true\n  end\n\n  create_table \"comments\", force: :cascade do |t|\n",
        )
        .write(
            "app/models/keystore.rb",
            "class Keystore < ApplicationRecord\n  def self.bulk_probe\n    first = Keystore.insert_all([{ key: \"a\", value: 1 }, { key: \"b\", value: 2 }])\n    skipped = Keystore.insert_all([{ key: \"a\", value: 9 }])\n    [first.columns, first.rows.flatten == Keystore.order(:id).pluck(:id), skipped.rows.length, Keystore.count]\n  end\nend\n",
        )
}

pub const SCRIPT: &str = r#"got = Keystore.bulk_probe
raise "got #{got.inspect}" unless got == [["id"], true, 0, 2]
puts "inserted rows passed"
"#;
