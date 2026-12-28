//! `array_as_json_elements_app` in the Spinel binary.

use super::array_as_json_elements_app;

#[test]
#[ignore = "requires the Spinel toolchain, run in its CI lane"]
fn an_array_as_json_maps_each_element_through_its_own_as_json() {
    let run = array_as_json_elements_app::app().run_spinel_with_db(array_as_json_elements_app::SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
