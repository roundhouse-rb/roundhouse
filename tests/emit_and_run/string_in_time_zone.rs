//! The Ruby half of `support/string_in_time_zone_app.rs`, and the strict targets' report.

use super::string_in_time_zone_app::{SCRIPT, app};

#[test]
fn string_in_time_zone_parses_in_the_apps_zone() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("in_time_zone passed"), "{}", run.stdout);
}

#[test]
fn string_in_time_zone_is_reported_where_no_runtime_parses_in_the_zone() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("String#in_time_zone")), "{errors:#?}");
}

/// A zone named in the call is no `Time.zone.parse`: it stays reported on the Ruby target too.
#[test]
fn string_in_time_zone_with_a_zone_of_its_own_is_reported() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.zoned(text)\n    \"#{text}\".in_time_zone(\"Tokyo\")\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("in_time_zone")), "{errors:#?}");
}

/// A request parameter's `in_time_zone` stays reported: `params[:at]&.in_time_zone` reaches the emitter through an
/// untyped `&.` local, where it cannot be spelled `Time.zone.parse`.
#[test]
fn a_parameters_in_time_zone_is_reported() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/zone\" => \"zones#show\"\n")
        .write(
            "app/controllers/zones_controller.rb",
            "class ZonesController < ApplicationController\n  def show\n    at = params[:at]&.in_time_zone\n    render plain: at.to_s\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("in_time_zone")), "{errors:#?}");
}

/// A String subclass keeps its nominal type (`Rails.env`'s StringInquirer), which the rewrite to `Time.zone.parse`
/// does not see, so its `in_time_zone` stays reported rather than reaching the runtime unanswered.
#[test]
fn a_string_subclass_in_time_zone_is_reported() {
    let (_, errors) = super::emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.env_zone\n    Rails.env.in_time_zone\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("in_time_zone")), "{errors:#?}");
}

/// A String subclass the app defines dispatches its String methods through String, but keeps its nominal type for the
/// rewrite: its `in_time_zone` stays reported.
#[test]
fn an_app_string_subclass_in_time_zone_is_reported() {
    let (_, errors) = super::emit_and_run::real_blog()
        .write("app/models/zone_text.rb", "class ZoneText < String\n  def marker\n    true\n  end\nend\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.text_zone\n    ZoneText.new(\"2026-12-01\").in_time_zone\n  end\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("in_time_zone")), "{errors:#?}");
}

/// `&nil` passes no block, as in Ruby: the call is rewritten like the bare one.
#[test]
fn string_in_time_zone_with_a_nil_block_argument_parses_in_the_apps_zone() {
    let run = super::emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.nil_block_probe(text)\n    \"#{text}\".in_time_zone(&nil).strftime(\"%F %T\")\n  end\n",
        )
        .run_ruby("got = Article.nil_block_probe(\"2026-12-02 10:00\")\nraise \"got #{got.inspect}\" unless got == \"2026-12-02 10:00:00\"\nputs \"nil block passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("nil block passed"), "{}", run.stdout);
}
