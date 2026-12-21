//! #2685 on the Ruby target. The shared app and script, and what they
//! check, are in `support/has_many_create_hash_var.rs`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/has_many_create_hash_var.rs"]
mod shared;

#[test]
fn a_has_many_create_with_a_hash_value_presets_the_owner_on_ruby() {
    let run = shared::app().run_ruby(shared::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("has_many create hash var passed"), "{}", run.stdout);
}
