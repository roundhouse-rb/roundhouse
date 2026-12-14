use super::bare_render_app::{TEST, app};

#[test]
fn a_bare_render_renders_the_actions_template() {
    app().run_test(TEST).assert_passes();
}
