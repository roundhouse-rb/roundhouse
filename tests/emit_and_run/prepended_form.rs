//! The Ruby half of `support/prepended_form_app.rs`.

use super::prepended_form_app::{app, script};

#[test]
fn a_form_with_a_prepended_initialize_answers_as_rails() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("prepended forms passed"), "{}", run.stdout);
}

/// A method the class has too runs after the module's, which one method of the name cannot do.
#[test]
fn a_prepended_method_the_form_defines_itself_is_reported() {
    for own in ["    def given = 1\n", "    attribute :given, :integer\n"] {
        let (_tree, errors) = app()
            .edit("app/models/form/scheme.rb", "    prepend AfterInitialize\n", &format!("{own}    prepend AfterInitialize\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        assert!(errors.iter().any(|e| e.contains("`prepend`")), "{own}: {errors:#?}");
    }
}
