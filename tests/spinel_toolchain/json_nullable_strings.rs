//! The native half of `emit_and_run::json_nullable_strings`.

use super::json_nullable_strings_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_array_of_strings_or_nil_is_written_as_rails_writes_it_natively() {
    app().run_spin_test(TEST).assert_passes();
}
