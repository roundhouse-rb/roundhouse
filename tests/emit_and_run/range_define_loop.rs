//! `(1..3).each` / `(1...3).each` over `define_method` in a class body:
//! each element's method by the name its key spells, a `send` and a
//! `"slot_#{slot}":` key the key completes read as the literal they become.

use super::range_define_loop_app::{SCRIPT, app};

#[test]
fn an_integer_range_loop_defines_one_method_per_element() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
