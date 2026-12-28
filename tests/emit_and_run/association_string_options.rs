use super::association_string_options_app::{SCRIPT, app};

#[test]
fn an_association_s_options_may_be_strings() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("association string options passed"), "{}", run.stdout);
}
