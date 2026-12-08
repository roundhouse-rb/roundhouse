//! Standard library, Rails, Nokogiri, Marcel, and Turbo catalog coverage:
//! `URI::MailTo::EMAIL_REGEXP`, `Nokogiri::HTML::DocumentFragment.parse`,
//! `Nokogiri::XML::Node`/`Text`, `Marcel::MimeType.for`, `Tempfile.create`,
//! `Array.try_convert`, `Turbo::StreamsChannel.broadcast_refresh_to`,
//! `ActiveSupport::Digest.hexdigest`, `ActionController::HttpAuthentication::Basic`,
//! `ActiveStorage::Analyzer::NullAnalyzer`, and standard exceptions
//! (`Regexp::TimeoutError`, `JSON::JSONError`, `ActionView::Template::Error`).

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
