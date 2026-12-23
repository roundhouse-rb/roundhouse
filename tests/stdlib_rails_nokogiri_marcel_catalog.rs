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

  def to_path_non_null
    Tempfile.open("x").to_path
  end

  def create_no_block
    Tempfile.create("x")
  end

  def instance_open_ignores_block
    Tempfile.new("x").open { "hello" }.path
  end

  def read_all
    Tempfile.new("x").read
  end

  def read_limited
    Tempfile.new("x").read(1)
  end

  def flush_file
    Tempfile.new("x").flush
  end

  def binmode_file
    Tempfile.new("x").binmode
  end

  def from_open_yield
    Tempfile.open("x") { |f| f.path }
  end

  def from_create_yield
    Tempfile.create("x") { |f| f.path }
  end

  def unlink_result
    Tempfile.new("x").unlink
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
        "Tempfile methods must type cleanly: {errors:?}"
    );
    let cls = app.library_classes.iter().find(|c| c.name.0.as_str() == "TempProbe").unwrap();
    let ty_of = |name: &str| cls.methods.iter().find(|m| m.name.as_str() == name).unwrap().body.ty.clone();
    let str_or_nil = roundhouse::ty::Ty::Union {
        variants: vec![roundhouse::ty::Ty::Str, roundhouse::ty::Ty::Nil].into(),
    };
    let bool_or_nil = roundhouse::ty::Ty::Union {
        variants: vec![roundhouse::ty::Ty::Bool, roundhouse::ty::Ty::Nil].into(),
    };
    let file_ty = roundhouse::ty::Ty::Class {
        id: roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("File")),
        args: vec![].into(),
    };
    for name in ["from_open", "from_create", "from_create_yield", "to_path_non_null", "instance_open_ignores_block", "read_all"] {
        assert_eq!(ty_of(name), Some(roundhouse::ty::Ty::Str), "{name}: {:?}", ty_of(name));
    }
    for name in ["without_block", "from_open_yield", "read_limited"] {
        assert_eq!(ty_of(name), Some(str_or_nil.clone()), "{name}: {:?}", ty_of(name));
    }
    for name in ["create_no_block", "flush_file", "binmode_file"] {
        assert_eq!(ty_of(name), Some(file_ty.clone()), "{name}: {:?}", ty_of(name));
    }
    assert_eq!(ty_of("unlink_result"), Some(bool_or_nil), "unlink_result: {:?}", ty_of("unlink_result"));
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

#[test]
fn coderabbit_fixes_verified_end_to_end() {
    // 1. CRuby runtime checks:
    //    - Initializer-only ActiveSupport::Digest boots cleanly + hash_digest_class= returns assigned class
    //    - HttpAuthentication::Basic.user_name_and_password preserves [] / ["u"] / ["u", "p:q"]
    //    - broadcast_refresh_to handles **attributes (method: :morph), blank/nil filtering, empty-stream guard,
    //      and shares StreamName.stream_name_from normalization with subscriptions
    //    - ActiveStorage::Analyzer & NullAnalyzer accept? run cleanly
    //    - rescue ActionView::Template::Error propagates unmatched RuntimeError without NameError
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "config/initializers/digest_boot.rb",
            "BOOT_DIGEST = ActiveSupport::Digest.hexdigest(\"boot\")\n",
        )
        .write(
            "app/models/runtime_checks.rb",
            r#"class RuntimeChecks
  def email_match?(addr)
    addr.to_s.match?(URI::MailTo::EMAIL_REGEXP)
  end

  def rescue_template_error
    raise RuntimeError, "original"
  rescue ActionView::Template::Error
    "caught"
  end

  def analyzer_accepts
    [ActiveStorage::Analyzer.accept?(nil), ActiveStorage::Analyzer::NullAnalyzer.accept?(nil)]
  end
end
"#,
        )
        .run_ruby(
            r##"
require "digest"
expected_boot = Digest::SHA256.hexdigest("boot")[0, 32]
raise "BOOT_DIGEST mismatch: #{BOOT_DIGEST.inspect}" unless BOOT_DIGEST == expected_boot

ret = (ActiveSupport::Digest.hash_digest_class = Digest::SHA256)
raise "setter must return assigned class, got #{ret.inspect}" unless ret == Digest::SHA256

# Basic auth credential array shape
req_struct = Struct.new(:authorization)
missing = ActionController::HttpAuthentication::Basic.user_name_and_password(req_struct.new(nil))
raise "missing auth expected [], got #{missing.inspect}" unless missing == []
colonless = ActionController::HttpAuthentication::Basic.user_name_and_password(
  req_struct.new("Basic #{Base64.strict_encode64("onlyuser")}")
)
raise "colonless expected ['onlyuser'], got #{colonless.inspect}" unless colonless == ["onlyuser"]
with_colons = ActionController::HttpAuthentication::Basic.user_name_and_password(
  req_struct.new(ActionController::HttpAuthentication::Basic.encode_credentials("alice", "p:a:s:s"))
)
raise "with_colons expected ['alice', 'p:a:s:s'], got #{with_colons.inspect}" unless with_colons == ["alice", "p:a:s:s"]

# Turbo broadcast_refresh_to: **attributes, flattening/filtering, empty-stream guard, shared normalizer
Broadcasts.reset_log!
Turbo::StreamsChannel.broadcast_refresh_to("agents", method: :morph, action: :remove, ACTION: :replace)
Turbo::StreamsChannel.broadcast_refresh_to(nil, "agents")
Turbo::StreamsChannel.broadcast_refresh_to(["agents", []])
Turbo::StreamsChannel.broadcast_refresh_to(nil, "", "   ")
custom = Class.new do
  def to_s = "display-7"
  def to_param = "token-7"
end.new
Turbo::StreamsChannel.broadcast_refresh_to(custom, :messages)
log = Broadcasts.log
raise "expected 4 broadcasts (empty skipped), got #{log.length}" unless log.length == 4
frag_morph = Broadcasts.render_fragment(action: log[0][:action], target: log[0][:target], html: log[0][:html], attributes: log[0][:attributes])
raise "expected method=\"morph\" in #{frag_morph.inspect}" unless frag_morph.include?('method="morph"')
raise "expected action=\"refresh\" in #{frag_morph.inspect}" unless frag_morph.include?('action="refresh"')
raise "extra action attr must not leak into #{frag_morph.inspect}" if frag_morph.include?('action="remove"') || frag_morph.downcase.include?('action="replace"')
raise "expected 'agents' for nil+agents, got #{log[1][:stream].inspect}" unless log[1][:stream] == "agents"
raise "expected 'agents' for nested empty, got #{log[2][:stream].inspect}" unless log[2][:stream] == "agents"
sub_stream = Turbo::Streams::StreamName.stream_name_from([custom, :messages])
raise "refresh stream #{log[3][:stream].inspect} != subscription stream #{sub_stream.inspect}" unless log[3][:stream] == sub_stream

# Analyzer & NullAnalyzer + ActionView::Template::Error rescue + EMAIL_REGEXP
checks = RuntimeChecks.new
raise "email_match? failed" unless checks.email_match?("a@b.co") && !checks.email_match?("nope")
raise "analyzer_accepts mismatch" unless checks.analyzer_accepts == [false, true]
got_err = begin
  checks.rescue_template_error
  nil
rescue RuntimeError => e
  e.message
end
raise "original RuntimeError should propagate, got #{got_err.inspect}" unless got_err == "original"
"##,
        )
        .assert_passes();

    // 2. Rust target emits a concrete regex for URI::MailTo::EMAIL_REGEXP (never undefined EMAIL_REGEXP)
    let (rust_dir, rust_errors) = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"contacts\", force: :cascade do |t|\n    t.string \"email\", null: false\n  end\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "app/models/contact.rb",
            "class Contact < ActiveRecord::Base\n  def valid_email?\n    email.to_s.match?(URI::MailTo::EMAIL_REGEXP)\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Rust);
    assert!(rust_errors.is_empty(), "Rust emit errors: {rust_errors:?}");
    let rust_src = std::fs::read_to_string(rust_dir.join("src/models/contact.rs")).unwrap_or_default();
    assert!(
        rust_src.contains("regex::Regex::new(") && !rust_src.contains("EMAIL_REGEXP"),
        "Rust should emit concrete Regex::new and never reference undefined EMAIL_REGEXP:\n{rust_src}"
    );

    // 3. Spinel refuses Nokogiri::XML::Node.new while CRuby accepts it
    let node_app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\nend\n",
            )
            .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
            .write(
                "app/models/node_probe.rb",
                "class NodeProbe\n  def make(html)\n    frag = Nokogiri::HTML::DocumentFragment.parse(html.to_s)\n    Nokogiri::XML::Node.new(\"span\", frag.document)\n  end\nend\n",
            )
    };
    let (_ruby_node_dir, ruby_node_errors) = node_app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(ruby_node_errors.is_empty(), "CRuby should accept Nokogiri::XML::Node.new: {ruby_node_errors:?}");
    let (_spinel_node_dir, spinel_node_errors) = node_app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(
        spinel_node_errors.iter().any(|e| e.contains("Nokogiri::XML::Node.new")),
        "Spinel must reject Nokogiri::XML::Node.new with a target-specific diagnostic, got: {spinel_node_errors:?}"
    );

    // 4. Test-only Marcel reference declares and requires marcel in CRuby tree
    let (test_marcel_dir, test_marcel_errors) = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write(
            "test/models/marcel_only_test.rb",
            "require \"test_helper\"\nclass MarcelOnlyTest < ActiveSupport::TestCase\n  test \"detects mime\" do\n    assert_equal \"text/plain\", Marcel::MimeType.for(name: \"a.txt\")\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(test_marcel_errors.is_empty(), "Test-only Marcel emit errors: {test_marcel_errors:?}");
    let test_gemfile = std::fs::read_to_string(test_marcel_dir.join("Gemfile")).unwrap_or_default();
    let test_helper = std::fs::read_to_string(test_marcel_dir.join("test/test_helper.rb")).unwrap_or_default();
    assert!(
        test_gemfile.contains("\"marcel\""),
        "Test-only Marcel should declare marcel in Gemfile:\n{test_gemfile}"
    );
    assert!(
        test_helper.contains("require \"marcel\""),
        "Test-only Marcel should require marcel in test_helper.rb:\n{test_helper}"
    );
}
