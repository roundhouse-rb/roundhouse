//! Selected by the native CI planner; its runner executes ignored native tests.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;
#[path = "support/sitemap_generator.rs"]
mod contract;

#[test]
#[ignore = "native CI suite; requires Spinel"]
fn the_compiled_sitemap_config_writes_what_the_gem_writes_on_spinel() {
    contract::app().run_spinel_with_db(&contract::script()).assert_passes();
}
