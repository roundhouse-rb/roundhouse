//! The Spinel side of `tests/params_reverse_merge_as_json.rs`: a permit
//! helper ending in `.reverse_merge(...)` answers the keys the request
//! sent plus the defaults, defaults first, and a plain helper sharing its
//! params class answers only the keys sent. Needs a Spinel compiler, so
//! `#[ignore]`d like its sibling suites; CI's `spinel-framework` job runs
//! it with `--ignored` (`scripts/ci-plan.py`'s `SPINEL_TESTS`).

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[path = "support/params_reverse_merge_app.rs"]
mod params_reverse_merge_app;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn reverse_merge_defaults_fill_the_value_map_on_spinel() {
    let run = params_reverse_merge_app::app().run_spinel(
        r##"
def probe(action, raw)
  c = GadgetsController.new
  c.params = { "gadget" => raw }
  c.process_action(action)
  c.response_body
end

def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

check("merged", probe(:merged, { "name" => "a", "admin" => "1" }),
  "{\"as_json\":{\"kind\":\"basic\",\"name\":\"a\"},\"to_h\":{\"kind\":\"basic\",\"name\":\"a\"}}")
check("sent", probe(:merged, { "name" => "a", "kind" => "pro" }),
  "{\"as_json\":{\"kind\":\"pro\",\"name\":\"a\"},\"to_h\":{\"kind\":\"pro\",\"name\":\"a\"}}")
check("plain", probe(:plain, { "name" => "a", "admin" => "1" }),
  "{\"as_json\":{\"name\":\"a\"},\"to_h\":{\"name\":\"a\"}}")
puts "params reverse_merge as_json passed (spinel)"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("params reverse_merge as_json passed (spinel)"), "{}", run.stdout);
}
