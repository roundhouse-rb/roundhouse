//! The Spinel side of `tests/params_as_json.rs` (#2184): `as_json` and
//! `to_json` on a permitted params value answer the provided permitted
//! keys, nested permits included, in the Spinel binary. Before, the
//! value raised at run time ("WidgetParams values are not supported
//! yet" through `ActiveSupport::JSON.jsonable`, or an undefined
//! `as_json`). Needs a Spinel compiler, so `#[ignore]`d like its sibling
//! suites; CI's `spinel-framework` job runs it with `--ignored`
//! (`scripts/ci-plan.py`'s `SPINEL_TESTS`).

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[path = "support/params_as_json_app.rs"]
mod params_as_json_app;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn as_json_and_to_json_answer_the_provided_permitted_keys_on_spinel() {
    let run = params_as_json_app::app().run_spinel(
        r##"
def probe(action, raw)
  c = ProbesController.new
  c.params = { "probe" => raw }
  c.process_action(action)
  c.response_body
end

def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

check("flat", probe(:flat, { "name" => "a", "admin" => "1" }), "{\"name\":\"a\"}")
check("both", probe(:flat, { "name" => "a", "kind" => "b" }), "{\"name\":\"a\",\"kind\":\"b\"}")
nested = { "name" => "a", "tags" => ["x", "y"], "meta" => { "a" => "1", "b" => "2" }, "admin" => "1" }
check("nested", probe(:nested, nested), "{\"name\":\"a\",\"tags\":[\"x\",\"y\"],\"meta\":{\"a\":\"1\"}}")
check("encoded", probe(:encoded, nested), "{\"name\":\"a\",\"tags\":[\"x\",\"y\"],\"meta\":{\"a\":\"1\"}}")
puts "params as_json passed (spinel)"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("params as_json passed (spinel)"), "{}", run.stdout);
}
