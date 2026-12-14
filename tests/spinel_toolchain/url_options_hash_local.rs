//! The Spinel lane of `emit_and_run::url_options_hash_local`.

use super::url_options_hash_local_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_options_hash_local_keeps_the_anchor_and_the_classes_host_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
