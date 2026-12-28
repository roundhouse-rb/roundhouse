//! `support/clock_columns_app.rs` on the Ruby target, and what the targets without its runtime report.

use super::clock_columns_app::{TEST, app, script};
use roundhouse::project::BuildTarget;

#[test]
fn a_time_column_is_a_time_of_day_as_in_rails() {
    for zoned in [false, true] {
        let run = app(zoned).run_ruby(&script(zoned));
        run.assert_passes();
        assert!(run.stdout.contains("time columns passed"), "{}", run.stdout);
    }
}

#[test]
fn a_time_column_is_loaded_submitted_and_rendered_as_in_rails() {
    for zoned in [false, true] {
        app(zoned).run_test(TEST).assert_passes();
    }
}

#[test]
fn an_app_without_a_time_column_ships_none_of_it() {
    for target in [BuildTarget::Ruby, BuildTarget::Jruby, BuildTarget::Spinel] {
        let (tree, _) = super::emit_and_run::real_blog().emit(target);
        assert!(!tree.join("runtime/active_record_clock_columns.rb").exists() && !tree.join("runtime/active_support_clock_parts.rb").exists());
        let boot = std::fs::read_to_string(tree.join("boot.rb")).expect("boot.rb");
        assert!(!boot.contains("clock"), "{boot}");
    }
}

fn strict_errors(zone: &str, body: &str) -> Vec<String> {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.time \"starts_at\"\n    t.datetime \"seen_at\"\n")
        .edit("config/application.rb", "config.load_defaults 8.1\n", &format!("config.load_defaults 8.1\n{zone}"))
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", &format!("class Article < ApplicationRecord\n  def probe\n    {body}\n  end\n\n"))
        .emit(BuildTarget::Rust);
    errors.into_iter().filter(|e| e.contains("time column")).collect()
}

#[test]
fn a_strict_target_reports_the_writes_it_would_keep_on_their_own_day() {
    for body in [
        "self.starts_at = Time.now",
        "self[:starts_at] = \"03:04\"",
        "update(starts_at: \"03:04\")",
        "Article.create(title: \"t\", starts_at: Time.utc(2026, 5, 6, 7, 8))",
        "Article.where(starts_at: \"03:04\").count",
        "self.starts_at = Time.utc(2000, 1, 1, 24, 0, 0)",
        "self.starts_at ||= Time.now",
    ] {
        assert_eq!(strict_errors("", body).len(), 1, "{body}");
    }
    for body in ["starts_at", "self.starts_at = nil", "self.starts_at = Time.utc(2000, 1, 1, 7, 8)", "self.seen_at = Time.now", "Article.where(title: \"03:04\").count", "Article.order(starts_at: :asc).to_a", "self.starts_at = self.starts_at"] {
        assert_eq!(strict_errors("", body), Vec::<String>::new(), "{body}");
    }
}

#[test]
fn a_strict_target_reports_reading_a_time_column_in_another_zone() {
    let zone = "    config.time_zone = \"Asia/Tokyo\"\n";
    assert_eq!(strict_errors(zone, "starts_at").len(), 1);
    assert_eq!(strict_errors(zone, "title"), Vec::<String>::new());
    let text = "self.starts_at = \"2000-01-01 03:04:00.000000\"";
    assert_eq!((strict_errors("", text).len(), strict_errors(zone, text).len()), (0, 1));
    for body in ["update_column(:starts_at, \"2000-01-01 03:04:00.000000\")", "Article.where(starts_at: \"2000-01-01 03:04:00.000000\").count"] {
        assert_eq!(strict_errors(zone, body), Vec::<String>::new(), "{body}");
    }
}

#[test]
fn a_strict_target_reports_a_subclasss_write() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit("db/schema.rb", "    t.string \"title\"\n", "    t.string \"title\"\n    t.string \"type\"\n    t.time \"starts_at\"\n")
        .write("app/models/late_article.rb", "class LateArticle < Article\n  def probe\n    self.starts_at = Time.now\n  end\nend\n")
        .emit(BuildTarget::Rust);
    assert_eq!(errors.iter().filter(|e| e.contains("time column")).count(), 1, "{errors:?}");
}
