//! Regression coverage for test-harness and test-support parity:
//!   1. `assert_match` / `assert_no_match` accepting `String` patterns (escaped as
//!      literal Regexp, matching Minitest).
//!   2. Discovering shared, included, and constant-referenced helper modules under
//!      `test/support/` alongside `test/test_helpers/`, plus top-level helper
//!      modules defined directly inside `test/test_helper.rb`.
//!   3. Carrying nested classes/structs defined inside reopened Rails test bases
//!      (e.g. `FakeSamlResponse = Struct.new(:nameid) { def is_valid? = true }` on
//!      `ActionDispatch::IntegrationTest`).
//!   4. Splicing app-wide `teardown do ... end` from `ActiveSupport::TestCase` (only that owner, and a
//!      `next` ending just its own block; a support file's helper module beside a class) in
//!      `test/test_helper.rb` alongside `setup do ... end`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn test_helper_assert_match_support_dir_nested_struct_and_teardown_run() {
    let schema = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "items", force: :cascade do |t|
    t.string "name", null: false
  end
end
"#;

    let routes = r#"Rails.application.routes.draw do
  get "/ping", to: "pings#show"
end
"#;

    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let app_controller = "class ApplicationController < ActionController::Base\nend\n";
    let item_rb = "class Item < ApplicationRecord\nend\n";
    let pings_controller_rb = r#"class PingsController < ApplicationController
  def show
    render plain: "pong [a.b+c]"
  end
end
"#;

    let tracker_rb = r#"class LifecycleTracker
  @events = []

  def self.record(event)
    @events << event
  end

  def self.events
    @events
  end
end
"#;

    let test_helper_rb = r#"require_relative "../config/environment"
require_relative "support/timing_helpers"

module ActiveSupport
  class TestCase
    setup do
      LifecycleTracker.record(:case_setup)
    end

    teardown do
      LifecycleTracker.record(:case_teardown)
    end

    teardown do
      next if LifecycleTracker.events.empty?
      LifecycleTracker.record(:guarded_teardown)
    end
  end
end

class ActionController::TestCase
  teardown do
    LifecycleTracker.record(:controller_teardown)
  end
end

class ActionDispatch::IntegrationTest
  include TimingHelpers

  FakeSamlResponse = Struct.new(:nameid) { def is_valid? = true }

  def build_fake_saml(email = "dev@corp.example")
    FakeSamlResponse.new(email)
  end
end

module ExtraRuleToggle
  def extra_rule_label
    "toggled"
  end
end
"#;

    let timing_helpers_rb = r#"module TimingHelpers
  def extract_tag(text)
    text[/\[([^\]]+)\]/, 1]
  end
end
"#;

    let item_assertions_rb = r##"class ItemAssertionStub
  def label
    "stub"
  end
end

module ItemAssertions
  DEFAULT_PREFIX = "item:".freeze

  def build_named_item(name: "Alpha")
    item = Item.create!(name: "#{DEFAULT_PREFIX}#{name}")
    assert_equal "#{DEFAULT_PREFIX}#{name}", item.name
    item
  end
end
"##;

    let diff_formatter_rb = r##"module DiffFormatter
  def self.format_pair(a, b)
    "#{a}->#{b}"
  end
end
"##;

    let integration_test_rb = r#"require "test_helper"
require_relative "../support/item_assertions"
require_relative "../support/diff_formatter"

class SupportSmokeTest < ActionDispatch::IntegrationTest
  include ItemAssertions
  include ExtraRuleToggle

  teardown do
    LifecycleTracker.record(:own_teardown)
  end

  test "assert_match escapes strings and support modules + nested structs work" do
    get "/ping"
    assert_response :success
    pat = "[a.b+c]"
    bad = "[axbxc]"
    assert_match pat, response.body
    assert_no_match bad, response.body
    assert_match /\[a\.b\+c\]/, response.body
    assert_no_match /\[axbxc\]/, response.body
    assert_equal "a.b+c", extract_tag(response.body)

    item = build_named_item(name: "Beta")
    assert_equal "item:Beta", item.name
    assert_equal "1->2", DiffFormatter.format_pair(1, 2)
    assert_equal "toggled", extra_rule_label

    fake = build_fake_saml("alice@example.com")
    assert_equal "alice@example.com", fake.nameid
    assert fake.is_valid?
  end

  test "app-wide setup and teardown ran around previous test" do
    assert_includes LifecycleTracker.events, :case_setup
    assert_includes LifecycleTracker.events, :own_teardown
    assert_includes LifecycleTracker.events, :case_teardown
    assert_includes LifecycleTracker.events, :guarded_teardown
    refute_includes LifecycleTracker.events, :controller_teardown
  end
end
"#;

    emit_and_run::empty_app()
        .write("db/schema.rb", schema)
        .write("config/routes.rb", routes)
        .write("app/models/application_record.rb", app_record)
        .write("app/controllers/application_controller.rb", app_controller)
        .write("app/models/item.rb", item_rb)
        .write("app/models/lifecycle_tracker.rb", tracker_rb)
        .write("app/controllers/pings_controller.rb", pings_controller_rb)
        .write("test/test_helper.rb", test_helper_rb)
        .write("test/support/timing_helpers.rb", timing_helpers_rb)
        .write("test/support/item_assertions.rb", item_assertions_rb)
        .write("test/support/diff_formatter.rb", diff_formatter_rb)
        .write("test/integration/support_smoke_test.rb", integration_test_rb)
        .run_test("test/models/support_smoke_test.rb")
        .assert_passes();
}
