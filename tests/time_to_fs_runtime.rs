//! `Time#to_fs` with no format, `:default` and `:rfc822`, run in the emitted Ruby app. Answers are ActiveSupport
//! 8.1.4.1's (#2709).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn a_bare_to_fs_and_rfc822_answer_as_active_support_does() {
    emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true",
            "  def self.fz_bare(a0)\n    Time.at(a0).utc.to_fs\n  end\n\n  def self.fz_default(a0)\n    Time.at(a0).utc.to_fs(:default)\n  end\n\n  def self.fz_rfc822(a0)\n    Time.at(a0).utc.to_fs(:rfc822)\n  end\n\n  validates :title, presence: true",
        )
        .run_ruby(
            r#"
got = [Article.fz_bare(0), Article.fz_default(0), Article.fz_rfc822(0)]
want = ["1970-01-01 00:00:00 UTC", "1970-01-01 00:00:00 UTC", "Thu, 01 Jan 1970 00:00:00 +0000"]
raise "got #{got.inspect}, want #{want.inspect}" unless got == want
puts "to_fs passed"
"#,
        )
        .assert_passes();
}

/// An attribute default is lowered where the app's formats are out of
/// reach, so its bare `to_fs` is kept as written: under an app's
/// `Time::DATE_FORMATS[:default] = "%s"`, ActiveSupport 8.1.4.1 answers
/// the epoch, where `to_s` would answer `"2026-…"` and `to_i` 2026.
#[test]
fn an_attribute_defaults_bare_to_fs_is_kept_as_written() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true",
            "  attribute :created_at, :datetime, default: -> { Time.at(Time.now.to_fs.to_i) }\n\n  validates :title, presence: true",
        )
        .write("config/initializers/time_formats.rb", "Time::DATE_FORMATS[:default] = \"%s\"\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let body = std::fs::read_to_string(emitted.join("app/models/article.rb")).expect("article.rb");
    let line = body.lines().find(|l| l.contains("Time.at(")).unwrap_or_else(|| panic!("no default:\n{body}")).trim();
    assert!(line.contains(".to_fs.to_i") && !line.contains(".to_s.to_i"), "{line}");
}

/// A format neither the app nor ActiveSupport's table names is reported where it is written: the call raises.
#[test]
fn an_unknown_format_is_reported() {
    let warnings = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true",
            "  def self.fz_epoch(a0)\n    Time.at(a0).utc.to_fs(:epoch)\n  end\n\n  validates :title, presence: true",
        )
        .lowering_warnings(roundhouse::project::BuildTarget::Ruby);
    assert!(warnings.iter().any(|w| w.message.contains("`epoch` is not a format we have measured")), "{warnings:#?}");
}
