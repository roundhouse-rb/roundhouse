//! The native half of `support/template_locals_values.rs`.

use super::template_locals_values_contract as shared;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_template_local_holds_a_render_and_takes_its_declared_default_natively() {
    let run = shared::app().run_spinel_with_db(shared::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("template locals: passed"), "{}", run.stdout);
}
