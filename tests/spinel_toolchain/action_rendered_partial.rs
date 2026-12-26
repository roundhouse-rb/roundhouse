//! The native half of `emit_and_run::action_rendered_partial`.

use super::action_rendered_partial_app as contract;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn a_partial_rendered_by_an_action_reads_its_ivars_natively() {
    let script = r##"def rendered(action)
  controller = PreviewsController.new
  controller.process_action(action)
  controller.body.to_s.strip
end
raise rendered(:whole) unless rendered(:whole) == "<h2>whole</h2>"
raise rendered(:string) unless rendered(:string) == "<h2>string</h2>"
raise rendered(:bare) unless rendered(:bare) == "<u>bare 2</u>"
"##;
    contract::app().run_spinel(script).assert_passes();
}
