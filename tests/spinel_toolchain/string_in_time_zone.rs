//! The native half of `support/string_in_time_zone_app.rs`.

use super::string_in_time_zone_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn string_in_time_zone_parses_in_the_apps_zone_natively() {
    let run = app().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("in_time_zone passed"), "{}", run.stdout);
}
