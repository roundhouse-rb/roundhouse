//! Regression tests for PR #44:
//! 1. `options_from_collection_for_select` is qualified as a framework view
//!    helper and implemented on `ActionView::ViewHelpers` (supporting method
//!    names, callables, and `selected:`/`disabled:` hashes/procs), returning
//!    safe option markup without double-escaping.
//! 2. `ActionView::ViewHelpers.select_options_for` accepts pre-rendered option
//!    markup (`SafeString` / `SafeOptionTags`) from `options_for_select` /
//!    `options_from_collection_for_select` verbatim while escaping plain Strings.
//! 3. `ActiveStorage::Blob.find_by` queries `active_storage_blobs` by Hash
//!    conditions (including `belongs_to :blob, class_name: "ActiveStorage::Blob"`).
//! 4. `String#upcase_first` and `String#downcase_first` work dynamically on
//!    untyped CRuby receivers.
//! 5. `for_each_test_body` visits test helper parameter defaults so expressions
//!    like `def cutoff(since = NOW - 3.hours)` are lowered cleanly.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const OPTIONS_VIEW: &str = r##"<%= form_with model: @article, url: "/articles" do |f| %>
  <%= f.select :title, options_for_select([["Alpha & <One>", "alpha"], ["Beta", "beta"]], @article.title) %>
<% end %>
<select id="collection_select"><%= options_from_collection_for_select(@items, :id, :title, @selected_id) %></select>
<select id="proc_select"><%= options_from_collection_for_select(@items, ->(a) { "k-#{a.id}" }, ->(a) { a.title.upcase }, selected: ->(a) { a.id == @selected_id }) %></select>
"##;

const OPTIONS_CONTROLLER: &str = r##"class OptionPagesController < ApplicationController
  def show
    @items = Article.order(:id).to_a
    @article = @items.first || Article.new(title: "beta")
    @selected_id = @items.last&.id
    render template: "articles/options_page"
  end
end
"##;

const TEST_HELPER_SRC: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
end
"##;

const DEFAULT_ARG_TEST: &str = r##"require "test_helper"

class TestHelperDefaultDurationTest < ActiveSupport::TestCase
  NOW = Time.utc(2026, 11, 19, 21, 0, 0)

  def cutoff(at = NOW, since = NOW - 3.hours)
    [at, since]
  end

  def dynamic_case(val)
    [val.upcase_first, val.downcase_first]
  end

  test "test helper parameter default durations and dynamic upcase_first/downcase_first" do
    at, since = cutoff
    assert_equal NOW, at
    assert_equal Time.utc(2026, 11, 19, 18, 0, 0), since

    pair = dynamic_case("helloWorld")
    assert_equal ["HelloWorld", "helloWorld"], pair
    assert_equal ["Árvore", "árvore"], dynamic_case("árvore")
    assert_equal ["", ""], dynamic_case("")
  end
end
"##;

#[test]
fn view_options_helpers_blob_find_by_and_string_case() {
    let run = emit_and_run::real_blog()
        .write("app/views/articles/options_page.html.erb", OPTIONS_VIEW)
        .write("app/controllers/option_pages_controller.rb", OPTIONS_CONTROLLER)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/option_pages\", to: \"option_pages#show\"\n",
        )
        .run_ruby(
            r##"
a1 = Article.create!(title: "beta", body: "first article body")
a2 = Article.create!(title: "Gamma <2>", body: "second article body")

require_relative "app/controllers/option_pages_controller"
ctrl = OptionPagesController.new
ActionController::Current.controller = ctrl
ctrl.show
html = ctrl.response_body.to_s

raise "expected f.select with options_for_select: #{html}" unless html.include?(%(<option value="alpha">Alpha &amp; &lt;One&gt;</option>))
raise "expected selected beta option: #{html}" unless html.include?(%(selected="selected" value="beta">Beta</option>))
raise "expected unescaped options_from_collection_for_select: #{html}" unless html.include?(%(<select id="collection_select"><option value="#{a1.id}">beta</option>))
raise "expected selected Gamma option: #{html}" unless html.include?(%(selected="selected" value="#{a2.id}">Gamma &lt;2&gt;</option>))
raise "expected proc options_from_collection_for_select: #{html}" unless html.include?(%(selected="selected" value="k-#{a2.id}">GAMMA &lt;2&gt;</option>))

# Plain String passed to select_options_for stays escaped
escaped = ActionView::ViewHelpers.select_options_for("<script>x</script>", nil)
raise "expected escaped plain string, got #{escaped}" unless escaped == "&lt;script&gt;x&lt;/script&gt;"

# ActiveStorage::Blob.find_by
ActiveRecord.adapter.execute_ddl(<<~SQL)
  CREATE TABLE IF NOT EXISTS active_storage_blobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    key TEXT NOT NULL,
    filename TEXT NOT NULL,
    content_type TEXT,
    metadata TEXT,
    service_name TEXT NOT NULL,
    byte_size INTEGER NOT NULL,
    checksum TEXT,
    created_at TEXT NOT NULL
  )
SQL
ActiveRecord.adapter.insert("active_storage_blobs", {
  "key" => "blob_k1",
  "filename" => "note.txt",
  "content_type" => "text/plain",
  "metadata" => "{}",
  "service_name" => "local",
  "byte_size" => 5,
  "checksum" => "abc",
  "created_at" => "2026-12-19 00:00:00"
})
b = ActiveStorage::Blob.find_by(key: "blob_k1")
raise "expected blob by key, got #{b.inspect}" unless b && b.filename.to_s == "note.txt"
b_by_id = ActiveStorage::Blob.find_by(id: b.id)
raise "expected blob by id" unless b_by_id && b_by_id.key == "blob_k1"
b_in = ActiveStorage::Blob.find_by(id: [b.id, 999_999])
raise "expected blob by array IN" unless b_in && b_in.id == b.id
raise "expected nil for empty array" unless ActiveStorage::Blob.find_by(id: []).nil?
raise "expected nil for missing key" unless ActiveStorage::Blob.find_by(key: "nope").nil?

puts "pr44_runtime_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "pr44_runtime_ok\n");
}

#[test]
fn test_helper_default_duration_and_dynamic_string_case() {
    let run = emit_and_run::real_blog()
        .write("test/test_helper.rb", TEST_HELPER_SRC)
        .write("test/models/test_helper_default_duration_test.rb", DEFAULT_ARG_TEST)
        .run_test("test/models/test_helper_default_duration_test.rb");
    run.assert_passes();
}
