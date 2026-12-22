//! `Time.zone.strptime` (ActiveSupport::TimeZone#strptime): the format's fields read in the app's zone, an
//! explicit offset or `%s` taken as given, and a string the format misses raising `ArgumentError` as in Rails.

use super::emit_and_run;

const STAMP: &str = r##"class Stamp
  def self.day(text)
    Time.zone.strptime(text, "%d %b, %Y")
  end

  def self.at(text, format)
    Time.zone.strptime(text, format)
  end
end
"##;

fn app(zone: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/stamp.rb", STAMP).edit(
        "config/application.rb",
        "    # config.time_zone = \"Central Time (US & Canada)\"",
        &format!("    config.time_zone = \"{zone}\""),
    )
}

// Read from ActiveSupport 8.1 (`Time.zone.strptime(...).utc.iso8601`).
const UTC: &str = r##"got = [
  Stamp.day("02 Jan, 2020").utc.iso8601,
  Stamp.at("2020-01-02 03:04 +0900", "%Y-%m-%d %H:%M %z").utc.iso8601,
  Stamp.at("1577934245", "%s").utc.iso8601,
]
raise got.inspect unless got == ["2020-01-02T00:00:00Z", "2020-01-01T18:04:00Z", "2020-01-02T03:04:05Z"]
frac = [
  Stamp.at("1700000000.5", "%s.%N").utc.iso8601(3),
  Stamp.at("2020-01-02 03:04:05.123456789 +0900", "%Y-%m-%d %H:%M:%S.%N %z").nsec,
]
raise frac.inspect unless frac == ["2023-11-14T22:13:20.500Z", 123456789]
begin
  Stamp.at("nope", "%Y")
  raise "no error"
rescue ArgumentError => e
  raise e.message unless e.message == "invalid date"
end
puts "zone strptime passed"
"##;

const TOKYO: &str = r##"got = Stamp.day("02 Jan, 2020").utc.iso8601
raise got unless got == "2020-01-01T15:00:00Z"
puts "zone strptime passed"
"##;

#[test]
fn zone_strptime_reads_in_the_apps_zone() {
    for (zone, script) in [("UTC", UTC), ("Tokyo", TOKYO)] {
        let run = app(zone).run_ruby(script);
        run.assert_passes();
        assert!(run.stdout.contains("zone strptime passed"), "{zone}: {}", run.stdout);
    }
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn zone_strptime_reads_in_the_apps_zone_on_spinel() {
    for (zone, script) in [("UTC", UTC), ("Tokyo", TOKYO)] {
        let run = app(zone).run_spinel(script);
        run.assert_passes();
        assert!(run.stdout.contains("zone strptime passed"), "{zone}: {}", run.stdout);
    }
}

#[test]
fn zone_strptime_is_reported_on_a_strict_target() {
    let (_, errors) = app("UTC").emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("Time.zone.strptime")), "{errors:#?}");
    // The call alone: not the whole-app Date refusal `app_uses_date` would bring.
    assert!(!errors.iter().any(|e| e.contains("Date-only values are not supported")), "{errors:#?}");
}
