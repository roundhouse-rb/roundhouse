//! `value.presence_in(I18n.config.available_locales_set)`, the allow-list
//! check a request's or a recipient's locale passes through. The gem's set
//! holds each available locale as a String and as a Symbol, so either
//! spelling answers itself and anything else nil; the pair is
//! `I18n.available_presence`, whatever the value's type. Expectations from
//! activesupport 8.1.4.1 with i18n 1.15.2 and `available_locales = [:en, :ja]`.
//! The Set alone has no runtime, so any other read of it is still refused.

use super::emit_and_run;

const PICKER: &str = r#"class LocalePicker
  def self.pick(value)
    value.presence_in(I18n.config.available_locales_set)
  end

  def self.pick_text(value)
    value.to_s.presence_in(I18n.config.available_locales_set)
  end

  def self.pick_rooted(value)
    value.presence_in(::I18n.config.available_locales_set)
  end

  def self.or_default(value)
    value.presence_in(I18n.config.available_locales_set) || I18n.default_locale
  end

  def self.for_record(record)
    record.try(:title).presence_in(I18n.config.available_locales_set) || I18n.default_locale
  end
end
"#;

/// A request's locale, typed a String by `params`, as a controller permits it.
const CONTROLLER: &str = r#"class LocalesController < ApplicationController
  def index
    render plain: allowed_locale(params[:locale]).inspect
  end

  private

  def allowed_locale(requested)
    requested.presence_in(I18n.config.available_locales_set)
  end
end
"#;

const ASSERTIONS: &str = r#"values = ["en", :en, "ja", :ja, "de", :de, nil, "", "EN", 1]
got = values.map { |v| LocalePicker.pick(v) }
raise "pick: #{got.inspect}" unless got == ["en", :en, "ja", :ja, nil, nil, nil, nil, nil, nil]
got = values.map { |v| LocalePicker.pick_rooted(v) }
raise "pick_rooted: #{got.inspect}" unless got == ["en", :en, "ja", :ja, nil, nil, nil, nil, nil, nil]
got = values.map { |v| LocalePicker.pick_text(v) }
raise "pick_text: #{got.inspect}" unless got == ["en", "en", "ja", "ja", nil, nil, nil, nil, nil, nil]
got = values.map { |v| LocalePicker.or_default(v) }
raise "or_default: #{got.inspect}" unless got == ["en", :en, "ja", :ja, :en, :en, :en, :en, :en, :en]
got = [LocalePicker.for_record(Article.new(title: "ja")), LocalePicker.for_record(Article.new(title: "fr")), LocalePicker.for_record(nil)]
raise "for_record: #{got.inspect}" unless got == ["ja", :en, :en]
"#;

const REQUESTS: &str = r#"got = ["locale=ja", "locale=de", "locale=JA", ""].map do |query|
  response = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/locales", "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  raise "GET /locales?#{query} answered #{response[0]}" unless response[0] == 200
  text = +""
  response[2].each { |part| text << part }
  text
end
raise "controller: #{got.inspect}" unless got == ["\"ja\"", "nil", "nil", "nil"]
puts "available locales presence passed"
"#;

/// Not through `Main`: a Spinel test boots without `main.rb`.
const DISPATCHES: &str = r#"require_relative "app/controllers/locales_controller"
got = [{ "locale" => "ja" }, { "locale" => "de" }, { "locale" => "JA" }, {}].map do |params|
  controller = LocalesController.new
  controller.request_method = "GET"
  controller.params = params
  controller.process_action(:index)
  controller.body
end
raise "controller: #{got.inspect}" unless got == ["\"ja\"", "nil", "nil", "nil"]
puts "available locales presence passed"
"#;

/// real-blog with a `/locales` route to `LocalesController#index`.
fn routed() -> emit_and_run::Overlay {
    emit_and_run::real_blog().edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/locales\", to: \"locales#index\"\n")
}

fn app() -> emit_and_run::Overlay {
    routed()
        .write("config/locales/ja.yml", "ja:\n  hello: \"konnichiwa\"\n")
        .write("app/models/locale_picker.rb", PICKER)
        .write("app/controllers/locales_controller.rb", CONTROLLER)
}

/// The Spinel emit, short of its toolchain: `I18n.available_presence` reports no error there either.
#[test]
fn the_spinel_emit_takes_the_available_locales_check() {
    let (_tree, errors) = app().emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn a_value_present_in_the_available_locales_set_is_itself() {
    let run = app().run_ruby(&format!("{ASSERTIONS}{REQUESTS}"));
    run.assert_passes();
    assert!(run.stdout.contains("available locales presence passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_value_present_in_the_available_locales_set_is_itself_on_spinel() {
    let run = app().run_spinel(&format!("{ASSERTIONS}{DISPATCHES}"));
    run.assert_passes();
    assert!(run.stdout.contains("available locales presence passed"), "{}", run.stdout);
}

/// A rooted `::I18n` keeps its root: the receiver is the set's own constant path, so a closer `I18n` cannot
/// shadow it. A run alone passes either way where nothing does.
#[test]
fn a_rooted_available_locales_set_keeps_its_root() {
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let picker = std::fs::read_to_string(emitted.join("app/models/locale_picker.rb")).unwrap();
    assert!(picker.contains("::I18n.available_presence(value)"), "{picker}");
    assert!(picker.contains(" I18n.available_presence(value)"), "{picker}");
}

/// Only `presence_in` reads the Set as a whole; `include?` on it has no runtime to call.
#[test]
fn the_available_locales_set_read_alone_is_still_refused() {
    let errors = routed()
        .write(
            "app/controllers/locales_controller.rb",
            "class LocalesController < ApplicationController\n  def index\n    render plain: I18n.config.available_locales_set.include?(params[:locale]).to_s\n  end\nend\n",
        )
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("no known method `available_locales_set`")), "{errors:?}");
}

/// The rewrite moves the receiver into the grounded call, so an implicit-self `presence_in(list)` has none to move
/// and stays refused, even over a String list: emitted as written, no runtime answers it.
#[test]
fn an_implicit_self_presence_in_is_still_refused() {
    let errors = emit_and_run::real_blog()
        .write("app/models/list_picker.rb", "class ListPicker\n  def pick\n    presence_in(%w[a b])\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("presence_in lacks a shared runtime/lowering implementation")), "{errors:?}");
}

/// The check in a source test: its body, a helper's default and a constant of the test class each lower as an app
/// method's would. Read in a test root the lowering skipped, `I18n.config.available_locales_set` is emitted as a call
/// to `I18n::Config#available_locales_set`, which has no runtime.
const LOCALE_TEST: &str = r#"require "test_helper"

class LocalePresenceTest < ActiveSupport::TestCase
  PICKED = "ja".presence_in(I18n.config.available_locales_set)

  test "a locale in the available set is itself, any other nil" do
    assert_equal "en", "en".presence_in(I18n.config.available_locales_set)
    assert_equal :ja, :ja.presence_in(I18n.config.available_locales_set)
    assert_nil "de".presence_in(I18n.config.available_locales_set)
    assert_equal "ja", PICKED
    assert_equal "en", allowed("en")
    assert_equal "ja", allowed("de")
  end

  test "a literal String or Symbol list is grounded as in an app body" do
    assert_equal "b", "b".presence_in(%w[a b])
    assert_nil "c".presence_in(%w[a b])
    assert_equal :b, :b.presence_in(%i[a b])
    assert_nil :c.presence_in(%i[a b])
  end

  private

  def allowed(value, fallback = "ja".presence_in(I18n.config.available_locales_set))
    value.presence_in(I18n.config.available_locales_set) || fallback
  end
end
"#;

#[test]
fn a_source_test_takes_the_available_locales_check() {
    let run = app().write("test/models/locale_presence_test.rb", LOCALE_TEST).run_test("test/models/locale_presence_test.rb");
    run.assert_passes();
    assert!(run.stdout.contains("2 tests passed"), "{}", run.stdout);
}

/// A test's own diagnostics are not reported, so nothing refuses a list there that the runtime cannot answer. One
/// inference cannot prove a String or Symbol Array stays the raw call, which fails when it runs, rather than
/// `ActiveSupport.presence_in`, which would answer nil where Rails answers the value.
#[test]
fn a_source_test_keeps_an_unproven_list_as_written() {
    let test = "require \"test_helper\"\n\nclass UnprovenPresenceTest < ActiveSupport::TestCase\n  test \"unproven\" do\n    assert_equal 2, 2.presence_in([1, 2])\n  end\nend\n";
    let (emitted, errors) = app().write("test/models/unproven_presence_test.rb", test).emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let emitted = std::fs::read_to_string(emitted.join("test/models/unproven_presence_test.rb")).unwrap();
    assert!(emitted.contains("2.presence_in([1, 2])"), "{emitted}");
}
