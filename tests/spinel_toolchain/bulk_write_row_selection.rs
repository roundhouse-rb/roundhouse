use super::bulk_write_row_selection_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_bulk_write_selects_the_rows_rails_selects_on_spinel() {
    app().run_spinel_with_db(&script()).assert_passes();
}
