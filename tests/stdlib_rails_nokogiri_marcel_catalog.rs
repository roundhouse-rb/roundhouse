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

#[test]
fn marcel_private_helpers_are_not_registered_as_public_api() {
    let service = r#"
class BadMarcel
  def pub
    Marcel::MimeType.for(name: "a.txt")
  end

  def ext
    Marcel::MimeType.for_extension("txt")
  end

  def declared
    Marcel::MimeType.for_declared_type("text/plain")
  end
end
"#;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/models/bad_marcel.rb", service),
    ]
    .into_iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);
    let marcel = analyzer
        .class_registry()
        .get(&roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("Marcel::MimeType")))
        .expect("Marcel::MimeType must be registered");
    assert!(marcel.class_methods.contains_key(&roundhouse::ident::Symbol::from("for")));
    assert!(!marcel.class_methods.contains_key(&roundhouse::ident::Symbol::from("for_extension")));
    assert!(!marcel.class_methods.contains_key(&roundhouse::ident::Symbol::from("for_declared_type")));

    let cls = app.library_classes.iter().find(|c| c.name.0.as_str() == "BadMarcel").unwrap();
    let pub_ty = cls.methods.iter().find(|m| m.name.as_str() == "pub").unwrap().body.ty.as_ref();
    let ext_ty = cls.methods.iter().find(|m| m.name.as_str() == "ext").unwrap().body.ty.as_ref();
    let dec_ty = cls.methods.iter().find(|m| m.name.as_str() == "declared").unwrap().body.ty.as_ref();
    assert_eq!(pub_ty, Some(&roundhouse::ty::Ty::Str));
    assert_ne!(ext_ty, Some(&roundhouse::ty::Ty::Str), "for_extension must not type as String");
    assert_ne!(dec_ty, Some(&roundhouse::ty::Ty::Str), "for_declared_type must not type as String");
}

#[test]
fn tempfile_open_and_create_adopt_block_return_type() {
    let service = r#"
class TempProbe
  def from_open
    Tempfile.open("x") { "hello" }.upcase
  end

  def from_create
    Tempfile.create("x") { "hello" }.upcase
  end

  def without_block
    Tempfile.open("x").path
  end
end
"#;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", "ActiveRecord::Schema.define do\nend\n"),
        ("app/models/temp_probe.rb", service),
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
        "Tempfile.open/create with block must propagate block return type: {errors:?}"
    );
    let cls = app.library_classes.iter().find(|c| c.name.0.as_str() == "TempProbe").unwrap();
    for name in ["from_open", "from_create", "without_block"] {
        let m = cls.methods.iter().find(|m| m.name.as_str() == name).unwrap();
        assert_eq!(m.body.ty.as_ref(), Some(&roundhouse::ty::Ty::Str), "{name}: {:?}", m.body.ty);
    }
}

#[test]
fn active_support_digest_and_turbo_broadcast_refresh_run_under_cruby_and_emit_for_spinel() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "rooms", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#;
    let room_model = r#"class Room < ActiveRecord::Base
  def to_s
    "room-#{id}"
  end
end
"#;
    let probe = r#"class RuntimeProbe
  def digest_of(str)
    ActiveSupport::Digest.hexdigest(str)
  end

  def refresh_room(room, req_id)
    Turbo::StreamsChannel.broadcast_refresh_to(room, :messages, request_id: req_id)
  end

  def refresh_plain
    Turbo::StreamsChannel.broadcast_refresh_to("agents")
  end
end
"#;
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", schema)
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\nend\n",
            )
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write("app/models/room.rb", room_model)
            .write("app/models/runtime_probe.rb", probe)
    };

    // 1. CRuby emit-and-run: ActiveSupport::Digest + broadcast_refresh_to record GID & escaped request_id.
    app()
        .run_ruby(
            r##"
require "digest"
probe = RuntimeProbe.new
expected = Digest::SHA256.hexdigest("hello")[0, 32]
got = probe.digest_of("hello")
raise "digest mismatch: got #{got.inspect}, expected #{expected.inspect}" unless got == expected

Broadcasts.reset_log!
room = Room.create!(name: "Lobby")
probe.refresh_room(room, 'a"b<c')
probe.refresh_plain

log = Broadcasts.log
raise "expected 2 broadcasts, got #{log.length}" unless log.length == 2

expected_stream = "#{room.to_gid_param}:messages"
raise "expected record GID stream #{expected_stream.inspect}, got #{log[0][:stream].inspect}" unless log[0][:stream] == expected_stream
frag0 = Broadcasts.render_fragment(action: log[0][:action], target: log[0][:target], html: log[0][:html], attributes: log[0][:attributes])
raise "expected escaped request-id attribute in #{frag0.inspect}" unless frag0.include?('request-id="a&quot;b&lt;c"')
raise "unescaped quote leaked into #{frag0.inspect}" if frag0.include?('request-id="a"b')

raise "expected plain stream 'agents', got #{log[1][:stream].inspect}" unless log[1][:stream] == "agents"
frag1 = Broadcasts.render_fragment(action: log[1][:action], target: log[1][:target], html: log[1][:html], attributes: log[1][:attributes])
raise "nil request_id should omit request-id attr in #{frag1.inspect}" if frag1.include?("request-id=")
"##,
        )
        .assert_passes();

    // 2. Spinel emit carries runtime/active_support_digest.rb + file-adjacent .rbs and requires it.
    let (spinel_dir, spinel_errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(spinel_errors.is_empty(), "Spinel emit errors: {spinel_errors:?}");
    let digest_rb = spinel_dir.join("runtime/active_support_digest.rb");
    let digest_rbs = spinel_dir.join("runtime/active_support_digest.rbs");
    assert!(digest_rb.exists(), "missing emitted {}", digest_rb.display());
    assert!(digest_rbs.exists(), "missing emitted {}", digest_rbs.display());
    let emitted_probe = std::fs::read_to_string(spinel_dir.join("app/models/runtime_probe.rb")).unwrap_or_default();
    assert!(
        emitted_probe.contains("runtime/active_support_digest"),
        "Spinel emitted RuntimeProbe should require runtime/active_support_digest:\n{emitted_probe}"
    );
}
