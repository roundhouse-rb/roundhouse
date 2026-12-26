//! The Ruby lane of `support/attachments_partial_app.rs`.

use super::attachments_partial_app::{SCRIPT, WANT, app};

#[test]
fn a_collection_of_attachments_renders_the_attachment_partial() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert_eq!(run.stdout.trim_end(), WANT, "{}", run.stdout);
}
