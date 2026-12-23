//! A Duration the lowering did not follow: a Hash's key, in JSON, added to a Date it could not type.
//! The expected values are Active Support 8.1.4's own.

#[test]
fn a_duration_stands_for_its_length() {
    let run = super::emit_and_run::real_blog().run_ruby(
        r##"day, hour, month = ActiveSupport::Duration.day(1), ActiveSupport::Duration.hour(1), ActiveSupport::Duration.month(1)
{
  "a key" => [{ day => 1 }[ActiveSupport::Duration.hours(24)], 1],
  "not 60's key" => [{ 60 => :n, ActiveSupport::Duration.minute(1) => :d }.size, 2],
  "json" => [[day.to_json, { "a" => [hour] }.to_json, ActiveSupport::Duration.seconds(1.5).to_json], ["86400", "{\"a\":[3600]}", "1"]],
  "modulo" => [(day % ActiveSupport::Duration.hours(5)).inspect, "4 hours"],
  "abs" => [(-day).abs, 86400],
  "date plus" => [(Date.new(2020, 1, 31) + month).to_s, "2020-02-29"],
  "date minus" => [(Date.new(2020, 1, 31) - month).to_s, "2019-12-31"],
  "days" => [(Date.new(2020, 1, 1) + 1).to_s, "2020-01-02"],
  "dates" => [(Date.new(2020, 1, 3) - Date.new(2020, 1, 1)).to_i, 2],
  "built" => [ActiveSupport::Duration.build(90061).inspect, "1 day, 1 hour, 1 minute, and 1 second"],
}.each { |name, (got, want)| raise "#{name}: want #{want.inspect}, got #{got.inspect}" unless got == want }
puts "duration value passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("duration value passed"), "{}", run.stdout);
}
