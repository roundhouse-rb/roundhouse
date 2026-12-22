//! The native half of `emit_and_run::sti_has_many`.

use super::sti_has_many_app::{SCRIPT, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_sti_subclass_holds_its_parents_has_many_natively() {
    let run = app()
        .without_rbs("`@mine ||= []` keeps a pending element type that the join with `[Comment.count]` drops, so the .rbs declares `Array[Integer]` for `[\"b\", 1]`")
        .run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("sti has_many passed"), "{}", run.stdout);
}
