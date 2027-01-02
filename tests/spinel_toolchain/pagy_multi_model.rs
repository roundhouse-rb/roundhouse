//! The Spinel lane of `emit_and_run::pagy::multi_model_paginator_on_native_ruby`.

use super::pagy_multi_model_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn multi_model_paginator_on_spinel() {
    let run = pagy_multi_model_app::app().run_spinel_with_db(pagy_multi_model_app::ASSERTIONS);
    run.assert_passes();
    assert!(run.stdout.contains("pagy43 multi-model spinel passed"), "{}", run.stdout);
}
