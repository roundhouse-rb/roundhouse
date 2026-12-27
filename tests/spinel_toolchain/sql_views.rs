//! The Spinel half of `support/sql_views_app.rs`.

use super::sql_views_app::{app, script};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_model_on_a_view_reads_its_query_s_rows_natively() {
    let run = app().run_spinel_with_db(&script());
    run.assert_passes();
    assert!(run.stdout.contains("views passed"), "{}", run.stdout);
}
