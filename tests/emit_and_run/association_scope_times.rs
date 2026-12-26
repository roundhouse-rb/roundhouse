use super::association_scope_times_app::{TEST, app};

#[test]
fn an_association_scope_reads_the_clock_as_rails_does() {
    app().run_test(TEST).assert_passes();
}
