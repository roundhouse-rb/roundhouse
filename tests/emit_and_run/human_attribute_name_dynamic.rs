//! `Model.human_attribute_name(attr)` of an attribute only known when it runs (Devise's FailureApp:
//! `scope_class.human_attribute_name(key)`) answers the locale's name for it, as Rails' does, and humanizes one the
//! locale does not name.

use super::emit_and_run;

const LOCALE: &str = "en:\n  activerecord:\n    attributes:\n      article:\n        title: \"Headline\"\n";

const SCRIPT: &str = r#"named = [:title, "body", :created_at].map { |attr| Article.human_attribute_name(attr) }
raise "names #{named.inspect}" unless named == ["Headline", "Body", "Created at"]
puts "dynamic human attribute name passed"
"#;

fn overlay() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("config/locales/en.yml", LOCALE)
}

#[test]
fn a_run_time_attribute_name_reads_the_locale() {
    let run = overlay().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dynamic human attribute name passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_run_time_attribute_name_reads_the_locale_natively() {
    let run = overlay().run_spinel(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("dynamic human attribute name passed"), "{}", run.stdout);
}

/// The locale's name is written into the emitted method as a Ruby String: a NUL before a digit (YAML `"H\0007"`,
/// the bytes Psych reads) keeps the digit, which Ruby would otherwise read into the NUL's escape.
#[test]
fn a_run_time_attribute_name_keeps_a_digit_after_a_nul() {
    let run = emit_and_run::real_blog()
        .write("config/locales/en.yml", "en:\n  activerecord:\n    attributes:\n      article:\n        title: \"H\\0007\"\n")
        .run_ruby(
            "got = [:title].map { |attr| Article.human_attribute_name(attr) }.first.bytes\n\
             raise \"bytes #{got.inspect}\" unless got == [72, 0, 48, 48, 55]\nputs \"nul name passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("nul name passed"), "{}", run.stdout);
}

/// And `#{` in it is text, not code of the emitted program (#2456).
#[test]
fn a_run_time_attribute_name_does_not_run_the_locales_text() {
    let run = emit_and_run::real_blog()
        .write("config/locales/en.yml", "en:\n  activerecord:\n    attributes:\n      article:\n        title: 'Caption #{2+2} #@a'\n")
        .run_ruby(
            "got = [:title].map { |attr| Article.human_attribute_name(attr) }.first\n\
             raise got.inspect unless got == 'Caption #{2+2} #@a'\nputs \"text name passed\"\n",
        );
    run.assert_passes();
    assert!(run.stdout.contains("text name passed"), "{}", run.stdout);
}
