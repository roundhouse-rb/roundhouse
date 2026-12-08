//! Standard library, Rails, Nokogiri, Marcel, and Turbo catalog coverage:
//! `URI::MailTo::EMAIL_REGEXP`, `Nokogiri::HTML::DocumentFragment.parse`,
//! `Nokogiri::XML::Node`/`Text`, `Marcel::MimeType.for`, `Tempfile.create`,
//! `Array.try_convert`, `Turbo::StreamsChannel.broadcast_refresh_to`,
//! `ActiveSupport::Digest.hexdigest`, `ActionController::HttpAuthentication::Basic`,
//! `ActiveStorage::Analyzer::NullAnalyzer`, and standard exceptions
//! (`Regexp::TimeoutError`, `JSON::JSONError`, `ActionView::Template::Error`).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app_from_tree;

#[test]
fn stdlib_rails_nokogiri_marcel_and_turbo_catalog_resolve() {
    let service = r##"
class CatalogCheck
  def email_valid?(addr)
    addr.to_s.match?(URI::MailTo::EMAIL_REGEXP)
  rescue Regexp::TimeoutError, JSON::JSONError, ActionView::Template::Error
    false
  end

  def sanitize_html(html)
    frag = Nokogiri::HTML::DocumentFragment.parse(html.to_s)
    span = Nokogiri::XML::Node.new("span", frag.document)
    text = Nokogiri::XML::Text.new("ok", frag.document)
    span.add_child(text)
    frag.to_html
  end

  def detect_mime(io, name)
    Marcel::MimeType.for(io, name: name)
  end

  def digest(str)
    ActiveSupport::Digest.hexdigest(str)
  end

  def null_analyzer?(klass)
    klass == ActiveStorage::Analyzer::NullAnalyzer
  end

  def basic_token(request)
    ActionController::HttpAuthentication::Basic.user_name_and_password(request).last
  end

  def temp_work
    Tempfile.create("probe") do |f|
      f.write("ok")
      f.path
    end
  end

  def coerce_array(val)
    Array.try_convert(val) || []
  end

  def notify_refresh
    Turbo::StreamsChannel.broadcast_refresh_to("agents")
  end
end
"##;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/models/catalog_check.rb", service),
    ]
    .into_iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);
    let errors: Vec<_> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(
        errors.is_empty(),
        "cataloged stdlib/Rails/Nokogiri/Marcel/Turbo constants & methods must resolve cleanly: {errors:?}"
    );
}

#[test]
fn marcel_emits_ruby_runtime_require_and_spinel_stub_facade() {
    let service = r##"
class MimeProbe
  def detect(name)
    Marcel::MimeType.for(name: name)
  end
end
"##;
    let app = || {
        emit_and_run::empty_app()
            .write(
                "db/schema.rb",
                "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n",
            )
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\nend\n",
            )
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write("app/models/mime_probe.rb", service)
    };

    let (ruby_dir, ruby_errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(ruby_errors.is_empty(), "Ruby emit errors: {ruby_errors:?}");
    let gemfile = std::fs::read_to_string(ruby_dir.join("Gemfile")).unwrap_or_default();
    let ruby_facades = std::fs::read_to_string(ruby_dir.join("runtime/gem_facades.rb")).unwrap_or_default();
    assert!(
        gemfile.contains("\"marcel\""),
        "Ruby Gemfile should declare marcel when app references Marcel:\n{gemfile}"
    );
    assert!(
        ruby_facades.contains("\"marcel\""),
        "Ruby gem_facades.rb should require marcel when app references Marcel:\n{ruby_facades}"
    );

    let (spinel_dir, spinel_errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(spinel_errors.is_empty(), "Spinel emit errors: {spinel_errors:?}");
    let spinel_facades = std::fs::read_to_string(spinel_dir.join("runtime/gem_facades.rb")).unwrap_or_default();
    assert!(
        spinel_facades.contains("module Marcel") && spinel_facades.contains("GemFacade.fail!(\"Marcel::MimeType.for\")"),
        "Spinel gem_facades.rb should carry the Marcel raising stub façade:\n{spinel_facades}"
    );
}
