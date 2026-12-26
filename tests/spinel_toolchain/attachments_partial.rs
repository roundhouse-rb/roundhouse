//! The native half of `emit_and_run::attachments_partial`.

use super::attachments_partial_app::{SCRIPT, WANT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_collection_of_attachments_renders_the_attachment_partial_natively() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
