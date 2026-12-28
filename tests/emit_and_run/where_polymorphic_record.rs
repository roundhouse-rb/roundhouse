//! `where_polymorphic_record_app` on CRuby.

use super::where_polymorphic_record_app;

#[test]
fn where_polymorphic_record_compares_its_polymorphic_name() {
    let run = where_polymorphic_record_app::app().run_ruby(where_polymorphic_record_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
