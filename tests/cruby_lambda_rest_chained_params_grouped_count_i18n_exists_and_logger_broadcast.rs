//! Regression tests for:
//! 1. `lambda do |*| ... end` preserving anonymous rest (`*__rest`) instead of
//!    lowering to 0-arity `lambda do ... end`.
//! 2. Chained `params[:comment][:images]` Symbol-key stringification in controllers.
//! 3. `for_each_test_body` lowering test class constants (`1.minute.from_now`)
//!    and emitting class-side test helpers (`def self.elf`) before constants.
//! 4. `singleton_class.attr_accessor` on modules/classes (including test-nested modules).
//! 5. Dynamic `as_json` calls on untyped receivers when the app defines `#as_json`.
//! 6. Grouped `Relation#count` returning a Hash (both in tests and via variable-held relations).
//! 7. Dynamic ActiveModel::Dirty column readers (`title_in_database`) on CRuby.
//! 8. `I18n.exists?`, `Rails::Logger#broadcast_to` / `#stop_broadcasting_to`, and
//!    Hash/Array forms of `assert_difference` / `assert_no_difference`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ENTRY_MODEL: &str = r#"class HistoryEntry
  attr_reader :label

  def initialize(label)
    @label = label
  end

  def as_json(_opts = nil)
    { label: @label }
  end
end
"#;

const HISTORY_FORMATTER: &str = r#"class HistoryFormatter
  def self.serialize(items)
    items.map(&:as_json)
  end
end
"#;

const ECHO_CONTROLLER: &str = r#"class EchoController < ApplicationController
  def create
    items = params[:payload].is_a?(Hash) ? Array(params[:payload][:items]) : []
    render json: { count: items.size, first: items.first }
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  root "articles#index"
  resources :articles do
    resources :comments
  end
  post "/echo", to: "echo#create"
end
"#;

const TEST_FILE: &str = r##"require "test_helper"

class ParityBatchControllerTest < ActionDispatch::IntegrationTest
  module ToggleHook
    singleton_class.attr_accessor :enabled

    def self.with_enabled
      self.enabled = true
      yield
    ensure
      self.enabled = false
    end
  end

  def self.make_header(tag = "BIN")
    "#{tag}-HEADER"
  end

  HEADER = make_header.freeze
  EXPIRES_AT = 1.minute.from_now

  test "lambda with anonymous rest accepts arbitrary arguments" do
    fn = lambda do |*|
      :accepted
    end
    assert_equal :accepted, fn.call("GET", "https://example.com", {}, "")
  end

  test "chained params symbol indexing reaches nested array" do
    post "/echo", params: { payload: { items: ["alpha", "beta"] } }
    assert_response :success
    body = JSON.parse(response.body)
    assert_equal 2, body["count"]
    assert_equal "alpha", body["first"]
  end

  test "class helpers before constants, duration in constants, and singleton_class.attr_accessor" do
    assert_equal "BIN-HEADER", HEADER
    assert EXPIRES_AT.is_a?(Time)
    assert_nil ToggleHook.enabled
    seen = ToggleHook.with_enabled { ToggleHook.enabled }
    assert_equal true, seen
    assert_equal false, ToggleHook.enabled
  end

  test "app-defined as_json through untyped map(&:as_json)" do
    rows = HistoryFormatter.serialize([HistoryEntry.new("one"), HistoryEntry.new("two")])
    assert_equal [{ label: "one" }, { label: "two" }], rows
  end

  test "grouped relation count returns a Hash in tests and via variable" do
    Article.create!(title: "Alpha", body: "Body long enough for alpha one")
    Article.create!(title: "Alpha", body: "Body long enough for alpha two")
    Article.create!(title: "Beta", body: "Body long enough for beta one")

    direct = Article.where(title: ["Alpha", "Beta"]).group(:title).count
    assert_equal({ "Alpha" => 2, "Beta" => 1 }, direct)

    rel = Article.where(title: ["Alpha", "Beta"]).group(:title)
    assert_equal({ "Alpha" => 2, "Beta" => 1 }, rel.group_count)
  end

  test "dynamic dirty column helpers, I18n.exists?, Rails.logger broadcast_to, and Hash assert_difference" do
    article = Article.create!(title: "Original", body: "A body that is long enough")
    article.reload
    article.title = "Updated"
    assert_equal "Original", article.title_in_database
    assert_equal true, article.title_changed?
    assert_equal "Original", article.title_was

    assert_equal false, I18n.exists?("definitely.missing.key")

    { a: 1, b: 2 }.assert_valid_keys(:a, :b, :c)
    assert_raises(ArgumentError) { { a: 1, z: 9 }.assert_valid_keys(:a, :b) }

    io = StringIO.new
    sub_logger = ActiveSupport::Logger.new(io)
    Rails.logger.broadcast_to(sub_logger)
    begin
      Rails.logger.info("hello-broadcast")
    ensure
      Rails.logger.stop_broadcasting_to(sub_logger)
    end
    Rails.logger.info("after-stop")
    assert_includes io.string, "hello-broadcast"
    assert_not_includes io.string, "after-stop"

    assert_difference({ -> { Article.count } => 1, -> { Comment.count } => 0 }) do
      Article.create!(title: "Counted", body: "A body that is long enough")
    end
    assert_no_difference([-> { Article.count }, -> { Comment.count }]) do
      nil
    end
  end
end
"##;

#[test]
fn cruby_lambda_rest_chained_params_grouped_count_i18n_exists_and_logger_broadcast() {
    let namespaced_test = r##"require "test_helper"

module Suite
  class NamespacedHelperTest < ActiveSupport::TestCase
    def self.helper
      "NS-OK"
    end

    VALUE = helper.freeze

    test "namespaced test keeps class helpers on the leaf test class" do
      assert_equal "NS-OK", VALUE
      assert_equal "NS-OK", self.class.helper
    end
  end
end
"##;
    let compound_test = r##"require "test_helper"

module ActionText
  class CompoundHelperTest < ActiveSupport::TestCase
    def self.helper
      "AT-OK"
    end

    VALUE = helper.freeze

    test "runtime-namespaced compound test class keeps class helpers" do
      assert_equal "AT-OK", VALUE
      assert_equal "AT-OK", self.class.helper
    end
  end
end
"##;
    let overlay = || {
        emit_and_run::real_blog()
            .write("config/routes.rb", ROUTES)
            .write("app/models/history_entry.rb", ENTRY_MODEL)
            .write("app/models/history_formatter.rb", HISTORY_FORMATTER)
            .write("app/controllers/echo_controller.rb", ECHO_CONTROLLER)
            .write("test/controllers/parity_batch_controller_test.rb", TEST_FILE)
            .write("test/models/suite/namespaced_helper_test.rb", namespaced_test)
            .write("test/models/action_text/compound_helper_test.rb", compound_test)
    };
    overlay().run_test("test/controllers/parity_batch_controller_test.rb").assert_passes();
    overlay().run_test("test/models/suite_namespaced_helper_test.rb").assert_passes();
    overlay().run_test("test/models/action_text_compound_helper_test.rb").assert_passes();
}
