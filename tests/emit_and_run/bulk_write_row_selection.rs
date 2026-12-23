use super::bulk_write_row_selection_app::{app, script, ENTRY, EXPECTED, KEEPER, PROBE, SCHEMA, SCRIPT};

#[path = "../support/prerequisite.rs"]
mod prerequisite;

#[test]
fn a_bulk_write_selects_the_rows_rails_selects() {
    app().run_ruby(&script()).assert_passes();
}

#[test]
fn the_bulk_write_rows_match_rails() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping bulk write oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.logger = nil
ActiveRecord::Migration.verbose = false
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
{SCHEMA}{KEEPER}{ENTRY}{PROBE}{SCRIPT}print out
"##
    );
    let output = std::process::Command::new("ruby").args(["-e", &script]).output().expect("Rails oracle");
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
}
