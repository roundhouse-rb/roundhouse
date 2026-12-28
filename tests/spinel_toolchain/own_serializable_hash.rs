//! `own_serializable_hash_app` in the Spinel binary.

use super::own_serializable_hash_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_models_own_serializable_hash_is_its_json() {
    let run = own_serializable_hash_app::app().run_spinel_with_db(own_serializable_hash_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
