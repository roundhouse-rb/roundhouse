use super::emit_and_run;

/// `spin test` answers success for a path it finds no file at, so `run_spin_test` refuses a test file the emit did not
/// write (a `test/controllers/` file not named `*_controller_test.rb` is one), instead of passing with nothing run.
#[test]
#[should_panic(expected = "is not in the emitted Spinel tree")]
fn a_spin_test_the_emit_did_not_write_fails() {
    emit_and_run::real_blog().run_spin_test("test/controllers/never_written_test.rb");
}
