use super::to_json_escapes_app::{app, SCRIPT};

#[test]
fn to_json_can_sit_inside_a_script() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("to_json escapes passed"), "{}", run.stdout);
}

/// The lowering leaves a receiver of no known type to the runtime. A document that generates another is escaped once.
#[test]
fn an_untyped_receiver_escapes_too() {
    let run = app().run_ruby(
        r##"["<a>&", :"<a>&", ["<a>&"], { t: "<a>&" }].each do |value|
  text = value.to_json
  raise text if text.match?(/[<>&]/) || JSON.parse(text) != JSON.parse(JSON.generate(value))
  raise "escape: false" unless value.to_json(escape: false) == JSON.generate(value)
end
raise "JSON.generate" unless JSON.generate(["<a>"]) == "[\"<a>\"]"
puts "untyped passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("untyped passed"), "{}", run.stdout);
}
