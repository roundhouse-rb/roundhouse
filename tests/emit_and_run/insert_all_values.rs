//! The runtime's bulk inserts cast, scope and name columns as Rails does (#2460).

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::insert_all_values_app as contract;
use std::path::Path;

#[test]
fn bulk_inserts_answer_as_rails_does() {
    let run = contract::app().run_ruby(contract::DRIVER);
    run.assert_passes();
    assert_eq!(run.stdout, contract::EXPECTED, "stderr:\n{}", run.stderr);
}

/// Not in the script Spinel runs too: its time parser raises on a month's name, and its integers end where the column's do.
/// The answers are Rails 8.1.4's.
#[test]
fn a_named_month_is_read_and_a_wide_integer_refused() {
    let run = contract::app().run_ruby(
        r##"day = Entry.insert_all!([{ day: "Jan 2 2026" }], returning: [:day]).rows
at = Entry.insert_all!([{ at: "Jan 2 2026 3pm" }], returning: [:at]).rows
raise [day, at].inspect unless day == [["2026-01-02"]] && at[0][0][0, 16] == "2026-01-02 15:00"
got = [2**63, -(2**63) - 1, "9223372036854775808", 2**63 - 1, -(2**63)].map do |qty|
  Entry.where(label: "wide").insert_all!([{ ratio: 1.0, status: 0, day: nil, qty: qty }])
  "written"
rescue ActiveModel::RangeError, ActiveRecord::CheckViolation => e
  e.class.name
end
raise got.inspect unless got == ["ActiveModel::RangeError"] * 3 + ["written", "ActiveRecord::CheckViolation"]
"##,
    );
    run.assert_passes();
}

#[test]
fn the_expected_values_are_rails_own() {
    let helper = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r#"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping insert_all_values oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
{}{}{}{}{}{}{}"#,
        contract::SCHEMA, contract::ENTRY, contract::PARCEL, contract::SPECIAL, contract::CRATE, contract::SERVICE, contract::DRIVER,
    );
    let Some(out) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(out.status.success(), "stderr:\n{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), contract::EXPECTED);
}

/// `limit:` on an integer column, whose answers are Rails 8.1.4's on SQLite: the writer and `valid?` take any number, a
/// condition matches no row, and each write raises.
const LIMITED: &str = r##"def tried
  yield
rescue ActiveModel::RangeError => e
  e.message
end
range = ->(value, bytes) { "#{value} is out of range for ActiveRecord::ConnectionAdapters::SQLite3Adapter::SQLite3Integer with limit #{bytes} bytes" }
Article.create!(title: "low", body: "long enough body", size: -32768)
a = Article.create!(title: "high", body: "long enough body", size: 32767)
raise "stored" unless Article.order(:id).pluck(:size) == [-32768, 32767]
got = tried { Article.create!(title: "over", body: "long enough body", size: 32768) }
raise "create: #{got.inspect}" unless got == range.(32768, 2)
got = tried { Article.create!(title: "over", body: "long enough body", grade: 128) }
raise "one byte: #{got.inspect}" unless got == range.(128, 1)
a.size = 40000
raise "assigned" unless a.size == 40000 && a.valid? && a.changed == ["size"]
got = tried { a.save }
raise "save: #{got.inspect}" unless got == range.(40000, 2)
got = tried { a.update_column(:size, 40001) }
raise "update_column: #{got.inspect}" unless got == range.(40001, 2)
got = tried { Article.update_all(size: 40000) }
raise "update_all: #{got.inspect}" unless got == range.(40000, 2)
got = [Article.where(size: 40000).count, Article.where.not(size: 40000).count, Article.where(size: [32767, 40000]).count]
raise "where: #{got.inspect}" unless got == [0, 2, 1]
got = [tried { Article.create!(title: "over", body: "long enough body", level: :high) }, tried { Article.create!(title: "over", body: "long enough body", owner_id: 40000) }]
raise "enum, reference: #{got.inspect}" unless got == [range.(128, 1), range.(40000, 2)]
b = Article.create!(title: "low", body: "long enough body", level: :low, owner_id: 7)
raise "kept" unless Article.find(b.id).low? && Article.find(b.id).owner_id == 7 && Article.where.not(size: 40000).count == 3 && Article.where.not(owner_id: 40000).count == 3
b.destroy!
a = Article.find(a.id)
a.size = nil
a.save!
raise "nil" unless Article.find(a.id).size.nil? && Article.count == 2
"##;

fn limited_app() -> super::emit_and_run::Overlay {
    super::emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "t.string \"title\"",
            "t.string \"title\"\n    t.integer \"size\", limit: 2\n    t.integer \"grade\", limit: 1\n    t.integer \"level\", limit: 1\n    t.references \"owner\", type: :integer, limit: 2",
        )
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  validates :title, presence: true\n  enum :level, { low: 1, high: 128 }\n")
}

#[test]
fn an_integers_limit_is_checked_as_its_row_is_written() {
    limited_app().run_ruby(LIMITED).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_integers_limit_is_checked_as_its_row_is_written_on_spinel() {
    limited_app().run_spinel_with_db(LIMITED).assert_passes();
}

#[test]
fn a_strict_target_is_given_no_check_it_lacks() {
    let (tree, _app, _errors) = limited_app().emit_with_app(roundhouse::project::BuildTarget::Rust);
    let named = |pattern: &str| {
        let out = std::process::Command::new("grep").args(["-rlE", pattern]).arg(&*tree).output().expect("grep");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Not vacuously: the model's insert is in the tree.
    assert!(named("_adapter_insert").contains("article"));
    assert_eq!(named("within_bytes|in_integer_range"), "");
}
