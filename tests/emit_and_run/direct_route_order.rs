//! The Ruby lane of `support/direct_route_order_app.rs`.

use super::direct_route_order_app::{DIRECT_LAST, ROUTE_LAST, SCRIPT, direct_last, in_a_concern, repeated_route, route_last};

#[test]
fn a_direct_helper_after_its_route_replaces_the_route_helper() {
    let run = direct_last().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), DIRECT_LAST, "{}", run.stdout);
}

#[test]
fn a_route_after_a_direct_helper_replaces_it() {
    let run = route_last().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), ROUTE_LAST, "{}", run.stdout);
}

#[test]
fn a_later_route_without_a_name_replaces_no_direct_helper() {
    let run = repeated_route().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), DIRECT_LAST, "{}", run.stdout);
}

#[test]
fn a_direct_helper_in_a_concern_is_drawn_where_the_concern_is() {
    let run = in_a_concern().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), DIRECT_LAST, "{}", run.stdout);
}
