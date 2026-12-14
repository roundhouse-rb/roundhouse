//! The Spinel lane of `emit_and_run::bare_render`.

use super::bare_render_app::{TEST, app};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_bare_render_renders_the_actions_template_on_spinel() {
    app().run_spin_test(TEST).assert_passes();
}
