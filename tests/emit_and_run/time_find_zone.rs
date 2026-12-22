use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit(
        "app/models/article.rb",
        "  validates :title, presence: true\n",
        r#"  validates :title, presence: true

  def self.find_zone_name(name)
    Time.find_zone(name)&.name
  end

  def self.find_zone_offset(name)
    Time.find_zone(name)&.utc_offset
  end

  def self.find_zone_fallback(name)
    zone = Time.find_zone(name) || Time.find_zone("UTC")
    Time.at(0).in_time_zone(zone).strftime("%Y-%m-%d %H:%M %z")
  end

  def self.tokyo_offset
    Time.find_zone("Tokyo").utc_offset
  end

  def self.utc_local(text)
    Time.find_zone("UTC").iso8601(text)
  end
"#,
    )
}

const ASSERTIONS: &str = r#"
raise "UTC" unless Article.find_zone_name("UTC") == "UTC"
raise "Rails name" unless Article.find_zone_name("Tokyo") == "Tokyo"
raise "IANA name" unless Article.find_zone_name("Asia/Tokyo") == "Asia/Tokyo"
raise "invalid" unless Article.find_zone_name("NOT-A-TIMEZONE").nil?
raise "empty" unless Article.find_zone_name("").nil?
raise "nil" unless Article.find_zone_name(nil).nil?
raise "offset" unless Article.find_zone_offset("Tokyo") == 32400
raise "invalid offset" unless Article.find_zone_offset("Nowhere").nil?
raise "fallback" unless Article.find_zone_fallback("Nowhere") == "1970-01-01 00:00 +0000"
raise "local" unless Article.find_zone_fallback("Tokyo") == "1970-01-01 09:00 +0900"
# A literal Rails zone name always resolves, as in Rails: no nil guard.
raise "literal zone" unless Article.tokyo_offset == 32400
raise "iso8601" unless Article.utc_local("2026-01-02T03:04") == Time.utc(2026, 1, 2, 3, 4)
puts "Time.find_zone checks passed"
"#;

#[test]
fn time_find_zone_runs_in_emitted_ruby() {
    app().run_ruby(ASSERTIONS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn time_find_zone_runs_in_emitted_spinel() {
    app().run_spinel_with_rbs(ASSERTIONS).assert_passes();
}

/// The zone is a ruby-family runtime class: off the ruby family a lookup
/// by name is refused, naming the target, as a `tzinfo` read is.
#[test]
fn a_zone_lookup_is_refused_off_the_ruby_family() {
    use roundhouse::project::BuildTarget;
    for target in [BuildTarget::Typescript, BuildTarget::Crystal, BuildTarget::Go, BuildTarget::Rust] {
        let (_, errors) = app().emit(target);
        assert!(errors.iter().any(|e| e.contains("tzinfo not supported")), "{target:?}: {errors:?}");
    }
}
