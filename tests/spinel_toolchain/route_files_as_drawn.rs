//! The native lane of `support/route_files_as_drawn_app.rs` (#2438).

use super::route_files_as_drawn_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_route_file_is_drawn_as_rails_draws_it_natively() {
    let run = app().run_spinel(&SCRIPT.replace("Main.route_table", "RouteTable.table"));
    run.assert_passes();
    assert!(run.stdout.contains("routes as drawn passed"), "{}", run.stdout);
}
