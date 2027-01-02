//! `support/has_many_list_owners_app.rs` on Spinel, in one program: each of its scripts alone would build the same app again.

use super::has_many_list_owners_app::{APART, BLOCKS, EMPTIED, REFUSED, REPLACED, ROWS, SEEN, app, passes};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_record_made_on_a_list_has_its_owner_as_rails_gives_it_natively() {
    passes(app().run_spinel_with_db(&[EMPTIED, REFUSED, BLOCKS, ROWS, APART, SEEN, REPLACED].concat()));
}
