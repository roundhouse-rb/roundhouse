//! CRuby test-harness parity:
//!   1. `Object#stub` (Minitest::Mock) on CRuby `test/test_helper.rb` — owned,
//!      inherited (`.new`), instance, callable with kwargs, nested, and
//!      restored on exception; absent from production `boot.rb`.
//!   2. Stringification of scalar `params:` values on form/GET integration
//!      requests while preserving native JSON types for `as: :json` non-GET.
//!   3. Keyword-parameter preservation on reopened `ActiveSupport::TestCase`
//!      helpers that carry `**kwrest` or `*rest`.
//!   4. Discovery of direct non-test helper/stub modules under `test/*.rb`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

#[test]
fn cruby_test_harness_stub_params_reopened_kwrest_and_root_helpers() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :widgets do |t|
    t.string :title
    t.string :kind
    t.integer :count
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/echo", to: "echoes#show"
  post "/echo", to: "echoes#create"
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/widget.rb",
            r##"class Widget < ApplicationRecord
  def self.ping(label = "orig")
    "real:#{label}"
  end

  def greet(prefix = "hi")
    "#{prefix}:#{title}"
  end
end
"##,
        )
        .write(
            "app/controllers/echoes_controller.rb",
            r#"class EchoesController < ApplicationController
  def show
    render json: {
      after_class: params[:after].class.name,
      after: params[:after],
      flag_class: params[:flag].class.name,
      flag: params[:flag],
      nested_class: params[:nested][:id].class.name,
      nested_id: params[:nested][:id],
      item_class: params[:items].first.class.name,
      item_first: params[:items].first
    }
  end

  def create
    render json: {
      after_class: params[:after].class.name,
      after: params[:after],
      flag_class: params[:flag].class.name,
      flag: params[:flag],
      nested_class: params[:nested][:id].class.name,
      nested_id: params[:nested][:id],
      item_class: params[:items].first.class.name,
      item_first: params[:items].first
    }
  end
end
"#,
        )
        .write(
            "test/widget_stubs.rb",
            r#"module WidgetStubs
  DEFAULT_KIND = "stubbed"

  def stub_kind(override: nil)
    override || DEFAULT_KIND
  end
end
"#,
        )
        .write(
            "test/test_helper.rb",
            r##"require_relative "widget_stubs"

class ActiveSupport::TestCase
  def build_widget(title: "Default", **choices)
    Widget.create!({ title: title, kind: "std", count: 1 }.merge(choices))
  end

  def collect_tags(*names, prefix: "t")
    names.map { |n| "#{prefix}:#{n}" }
  end
end
"##,
        )
        .write(
            "test/integration/harness_parity_test.rb",
            r##"require "test_helper"

class HarnessParityTest < ActionDispatch::IntegrationTest
  include WidgetStubs

  test "Object#stub works for owned, inherited, instance, nested, and restores on raise" do
    # Owned singleton method
    assert_equal "real:a", Widget.ping("a")
    Widget.stub(:ping, ->(label) { "stub:#{label}" }) do
      assert_equal "stub:a", Widget.ping("a")
      # Nested stub on the same method
      Widget.stub(:ping, "inner") do
        assert_equal "inner", Widget.ping("a")
      end
      assert_equal "stub:b", Widget.ping("b")
    end
    assert_equal "real:c", Widget.ping("c")

    # Inherited method (.new from Class) + restoration after exception
    fake = Widget.new(title: "fake")
    assert_raises(RuntimeError) do
      Widget.stub(:new, fake) do
        assert_same fake, Widget.new(title: "ignored")
        raise "boom"
      end
    end
    restored = Widget.new(title: "restored")
    assert_equal "restored", restored.title
    refute_same fake, restored

    # Instance method stub
    w = Widget.new(title: "box")
    assert_equal "hi:box", w.greet
    w.stub(:greet, "override") do
      assert_equal "override", w.greet
    end
    assert_equal "hi:box", w.greet
  end

  test "GET and form POST stringify scalar params while JSON POST preserves native types" do
    get "/echo", params: { after: 0, flag: true, nested: { id: 7 }, items: [ 1, 2 ] }
    assert_response :success
    body = JSON.parse(response.body)
    assert_equal "String", body["after_class"]
    assert_equal "0", body["after"]
    assert_equal "String", body["flag_class"]
    assert_equal "true", body["flag"]
    assert_equal "String", body["nested_class"]
    assert_equal "7", body["nested_id"]
    assert_equal "String", body["item_class"]
    assert_equal "1", body["item_first"]

    get "/echo", params: { after: 0, flag: false, nested: { id: 9 }, items: [ 3 ] }, as: :json
    assert_response :success
    get_json = JSON.parse(response.body)
    assert_equal "String", get_json["after_class"]
    assert_equal "0", get_json["after"]
    assert_equal "false", get_json["flag"]

    post "/echo", params: { after: 42, flag: true, nested: { id: 8 }, items: [ 4 ] }
    assert_response :success
    form_post = JSON.parse(response.body)
    assert_equal "String", form_post["after_class"]
    assert_equal "42", form_post["after"]
    assert_equal "String", form_post["flag_class"]
    assert_equal "true", form_post["flag"]

    post "/echo", params: { after: 42, flag: true, nested: { id: 8 }, items: [ 4 ] }, as: :json
    assert_response :success
    json_post = JSON.parse(response.body)
    assert_equal "Integer", json_post["after_class"]
    assert_equal 42, json_post["after"]
    assert_equal "TrueClass", json_post["flag_class"]
    assert_equal true, json_post["flag"]
    assert_equal "Integer", json_post["nested_class"]
    assert_equal 8, json_post["nested_id"]
    assert_equal "Integer", json_post["item_class"]
    assert_equal 4, json_post["item_first"]
  end

  test "reopened test base helpers with **kwrest or *rest keep source keywords" do
    w = build_widget(title: "Alpha", kind: stub_kind, count: 5)
    assert_equal "Alpha", w.title
    assert_equal "stubbed", w.kind
    assert_equal 5, w.count

    w2 = build_widget(count: 9)
    assert_equal "Default", w2.title
    assert_equal "std", w2.kind
    assert_equal 9, w2.count

    assert_equal [ "p:a", "p:b" ], collect_tags("a", "b", prefix: "p")
  end
end
"##,
        )
        .run_test("test/models/harness_parity_test.rb");

    run.assert_passes();

    // Production boot.rb must not define Object#stub.
    let boot = std::fs::read_to_string(run.emitted.join("boot.rb")).expect("read boot.rb");
    assert!(!boot.contains("def stub("), "Object#stub must be test-only, not in boot.rb");
    let helper = std::fs::read_to_string(run.emitted.join("test/test_helper.rb")).expect("read test_helper.rb");
    assert!(helper.contains("def stub("), "CRuby test_helper.rb should define Object#stub");
}

#[test]
fn spinel_test_helper_does_not_emit_cruby_object_stub() {
    let (emitted, _errors) = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema.define(version: 1) do\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .emit(BuildTarget::Spinel);
    let helper = std::fs::read_to_string(emitted.as_path().join("test/test_helper.rb")).expect("read test_helper.rb");
    assert!(
        !helper.contains("def stub("),
        "Spinel AOT test_helper.rb must not emit CRuby Object#stub"
    );
}
