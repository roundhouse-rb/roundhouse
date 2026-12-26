//! #2661, native, over `support/render_to_string_html_app.rs`.

use super::render_to_string_html_app::{app, ANSWERS};

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn render_to_string_html_answers_its_string_natively() {
    app()
        .run_spinel_with_db(&format!(
            r##"{ANSWERS}.each do |action, status, text|
  controller = GadgetsController.new
  controller.process_action(action)
  raise "#{{action}}: #{{controller.status}} #{{controller.body}}" unless controller.status == status && controller.body == text
end
"##
        ))
        .assert_passes();
}
