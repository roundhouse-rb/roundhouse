//! The native half of `emit_and_run::faker_shape_gem`.

use super::faker_shape_gem;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_faker_shaped_gem_parses_its_tokens_natively() {
    let run = faker_shape_gem::overlay().run_spinel(faker_shape_gem::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("faker shape OK"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_token_whose_method_takes_an_argument_raises_natively() {
    let run = faker_shape_gem::arity_overlay().run_spinel(faker_shape_gem::ARITY_ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("faker arity OK"), "{}", run.stdout);
}
