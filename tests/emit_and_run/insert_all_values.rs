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
