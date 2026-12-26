//! PostgreSQL: what a bulk insert writes and answers (#2460), on the Ruby target against native Rails.
//!
//! Needs ROUNDHOUSE_PG_TEST_URL and the pg gem (tests/support/pg_probe.rs).
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/pg_probe.rs"]
mod pg_probe;

const STRUCTURE: &str = r#"CREATE TABLE entries (
    id bigserial NOT NULL,
    title character varying,
    "order" character varying,
    "sortKey" character varying,
    rank integer,
    published boolean,
    CONSTRAINT entries_pkey PRIMARY KEY (id),
    CONSTRAINT entries_rank CHECK ((rank >= 0))
);

CREATE UNIQUE INDEX idx_entries_sort ON entries USING btree ("sortKey");
"#;

const DATABASE_YML: &str = r#"default: &default
  adapter: postgresql
  encoding: unicode

test:
  <<: *default
  database: rh_spec_insert_all_values
"#;

const PROBE: &str = r##"class InsertAllValuesProbe
  def self.line(name, result) = "#{name}: #{result.columns.inspect} #{result.rows.inspect}"

  def self.lines
    out = []
    out << line("boolean", Entry.insert_all!([{ title: "d", rank: 4, published: true }, { title: "e", rank: 5, published: false }], returning: %w[title published]))
    out << line("cast", Entry.insert_all!([{ rank: "6 units", published: 1 }, { rank: 7.9, published: "off" }, { rank: nil, published: nil }], returning: %w[rank published]))
    begin
      Entry.insert_all!([{ rank: "-1 unit" }])
    rescue ActiveRecord::CheckViolation
      out << "check: CheckViolation"
    end
    out << line("reserved", Entry.insert_all!([{ order: "first", rank: 1 }], returning: [:order, :rank, :order]))
    out << line("cased", Entry.insert!({ sortKey: "k", rank: 1 }, returning: [:sortKey]))
    skipped = Entry.insert_all([{ sortKey: "k", rank: 2 }], unique_by: :sortKey, returning: [:rank])
    out << "skipped: #{skipped.rows.inspect}"
    Entry.upsert_all([{ sortKey: "k", rank: 3, order: "second" }], unique_by: :sortKey)
    out << "upsert: #{Entry.find_by(rank: 3).order}"
    out
  end
end
"##;

const EXPECTED: [&str; 7] = [
    r#"boolean: ["title", "published"] [["d", true], ["e", false]]"#,
    r#"cast: ["rank", "published"] [[6, true], [7, false], [nil, nil]]"#,
    "check: CheckViolation",
    r#"reserved: ["order", "rank", "order"] [["first", 1, "first"]]"#,
    r#"cased: ["sortKey"] [["k"]]"#,
    "skipped: []",
    "upsert: second",
];

const LOADS: [&str; 3] = ["app/models/application_record", "app/models/entry", "app/models/insert_all_values_probe"];

const FILES: [(&str, &str); 7] = [
    ("roundhouse.yml", ""),
    ("config/database.yml", DATABASE_YML),
    ("config/routes.rb", "Rails.application.routes.draw do\nend\n"),
    ("db/structure.sql", STRUCTURE),
    ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n"),
    ("app/models/entry.rb", "class Entry < ApplicationRecord\nend\n"),
    ("app/models/insert_all_values_probe.rb", PROBE),
];

#[test]
fn bulk_inserts_answer_as_native_rails_does_on_postgresql() {
    let overlay = FILES.iter().fold(emit_and_run::empty_app(), |app, (path, text)| app.write(path, text));
    let (emitted, errors) = overlay.emit(roundhouse::project::BuildTarget::Ruby);
    let Some((native, emitted_lines)) =
        pg_probe::native_and_emitted("insert-all-values", &FILES, &emitted, "rh_spec_insert_all_values", "InsertAllValuesProbe", &LOADS)
    else {
        return;
    };
    assert_eq!(native, EXPECTED, "native");
    let errors: Vec<&String> = errors.iter().filter(|e| !e.contains("database_adapter not supported")).collect();
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(emitted_lines, native, "emitted");
}
