//! Regression tests for PR #43 compiler fixes:
//! 1. JSON / `serialize :, coder: JSON` fixtures with YAML scalars or
//!    ERB `<%= expr.to_json.inspect %>` write raw JSON via `_write_<col>_json_raw`
//!    without double-encoding through `RoundhouseJsonColumn.dump`.
//! 2. `MultiAssign` with multi-statement `Seq` RHS (e.g. `a, b = Current.set(...) { ... }`)
//!    parenthesizes the RHS in Ruby emission.
//! 3. Expression-position `yield` in a partial (`<% slot = yield %>`) lowers to
//!    `ActionView::ViewHelpers.raw(yield_body.to_s)` so rendering without a block
//!    returns empty markup instead of `LocalJumpError`, and rendering with a block
//!    keeps HTML unescaped.
//! 4. Helper `@ivar` reads (including parameter defaults `def cmd(acc = @account)`)
//!    resolve via `ActionController::Current.controller.instance_variable_get(:@account)`
//!    even when some controller defines a method of the same name (`def account`).
//! 5. Spliced constants from reopened `ActiveSupport::TestCase` in `test_helper.rb`
//!    are prepended ahead of the test class's own constants and unqualified on
//!    `tm.constants` so `ISSUER = V360_ISSUER` loads without NameError.
//! 6. `Prism` / `Prism::Node` stdlib constants analyze cleanly and auto-require `"prism"`.
//! 7. `record.errors.full_messages` on `BuildTarget::Ruby` lowers to `record.errors.to_a`
//!    so callers get an `Array[String]` even when `ErrorMessages` iterates error objects.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ARTICLE_SERIALIZED: &str = r##"class Article < ApplicationRecord
  serialize :body, coder: JSON

  def self.multi_assign_via_current
    a, b = Current.set(tag: "ok") do
      [Current.tag, "second"]
    end
    [a, b]
  end

  def self.prism_check(code)
    res = Prism.parse(code)
    [res.errors.empty?, res.value.is_a?(Prism::Node)]
  end

  def self.formatted_errors
    a = new(title: "")
    a.valid?
    a.errors.full_messages.map { |m| m.delete_suffix(".") }
  end
"##;

const CURRENT_MODEL: &str = r##"class Current < ActiveSupport::CurrentAttributes
  attribute :tag
end
"##;

const FIXTURE_JSON: &str = r##"one:
  title: JsonFixture
  body: <%= { "k" => "v" }.to_json.inspect %>
two:
  title: RawFixture
  body: '{"raw":true}'
"##;

const PANEL_PARTIAL: &str = r##"<% inner = yield %>
<div class="panel"><% if inner.present? %><section><%= inner %></section><% else %><p>empty</p><% end %></div>
"##;

const PANEL_VIEW: &str = r##"<%= render "articles/panel" %>
<%= render "articles/panel" do %><strong>hello</strong><% end %>
<p><%= helper_with_default %></p>
"##;

const HELPER_WITH_COLLISION: &str = r##"module ArticlesHelper
  def helper_with_default(val = @account)
    "acc=#{val}"
  end
end
"##;

const COLLIDING_CONTROLLER: &str = r##"class PanelsController < ApplicationController
  def show
    @account = "from_ivar"
    render template: "articles/panel_page"
  end

  private
    def account
      "wrong_method"
    end
end
"##;

const TEST_HELPER_CONST: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
  fixtures :all
  SHARED_PREFIX = "https://example.test".freeze
  SHARED_ENDPOINT = "#{SHARED_PREFIX}/token".freeze
end
"##;

const CONST_AND_FIXTURE_TEST: &str = r##"require "test_helper"

class JsonFixtureAndConstTest < ActiveSupport::TestCase
  MY_PREFIX = SHARED_PREFIX
  MY_ENDPOINT = SHARED_ENDPOINT

  test "spliced test_helper constants and serialized json fixtures work" do
    assert_equal "https://example.test", MY_PREFIX
    assert_equal "https://example.test/token", MY_ENDPOINT

    one = articles(:one)
    assert_equal({ "k" => "v" }, one.body)
    assert_equal({ "k" => "v" }, Article.find(one.id).body)

    two = articles(:two)
    assert_equal({ "raw" => true }, two.body)
    assert_equal({ "raw" => true }, Article.find(two.id).body)
  end
end
"##;

#[test]
fn compiler_multiassign_view_yield_helper_ivar_prism_and_full_messages() {
    let run = emit_and_run::real_blog()
        .write("app/models/current.rb", CURRENT_MODEL)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_SERIALIZED,
        )
        .write("app/helpers/articles_helper.rb", HELPER_WITH_COLLISION)
        .write("app/views/articles/_panel.html.erb", PANEL_PARTIAL)
        .write("app/views/articles/panel_page.html.erb", PANEL_VIEW)
        .write("app/controllers/panels_controller.rb", COLLIDING_CONTROLLER)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/panel\", to: \"panels#show\"\n",
        )
        .run_ruby(
            r##"
# 1. MultiAssign with Current.set Seq RHS
pair = Article.multi_assign_via_current
raise "expected [\"ok\", \"second\"], got #{pair.inspect}" unless pair == ["ok", "second"]

# 2. Prism stdlib constant & auto-require
prism_res = Article.prism_check("1 + 2")
raise "expected [true, true], got #{prism_res.inspect}" unless prism_res == [true, true]

# 3. errors.full_messages -> errors.to_a (Array[String])
msgs = Article.formatted_errors
raise "expected String full messages, got #{msgs.inspect}" unless msgs.is_a?(Array) && msgs.any? { |m| m.is_a?(String) && m.include?("Title") }

# 4. Partial expression-position yield (without block & with block, unescaped) + helper default @account colliding with controller `def account`
require_relative "app/controllers/panels_controller"
ctrl = PanelsController.new
ActionController::Current.controller = ctrl
ctrl.show
html = ctrl.response_body.to_s
raise "expected empty panel fallback: #{html}" unless html.include?("<p>empty</p>")
raise "expected unescaped yielded block: #{html}" unless html.include?("<section><strong>hello</strong></section>")
raise "expected helper default @account ivar (not controller method): #{html}" unless html.include?("<p>acc=from_ivar</p>")

puts "compiler_pr43_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "compiler_pr43_ok\n");
}

#[test]
fn serialized_json_fixtures_and_spliced_test_case_constants() {
    let run = emit_and_run::real_blog()
        .write("app/models/current.rb", CURRENT_MODEL)
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_SERIALIZED,
        )
        .write("test/fixtures/articles.yml", FIXTURE_JSON)
        .write("test/test_helper.rb", TEST_HELPER_CONST)
        .write("test/models/json_fixture_and_const_test.rb", CONST_AND_FIXTURE_TEST)
        .run_test("test/models/json_fixture_and_const_test.rb");
    run.assert_passes();
}

// An app that requires prism and reopens `Prism` keeps the require: its reopen is over the bundled library, not a
// replacement of it, so `Prism.parse` still answers.
#[test]
fn a_prism_reopen_after_its_require_keeps_the_library() {
    let run = emit_and_run::real_blog()
        .write(
            "app/models/prism_probe.rb",
            "require \"prism\"\n\nmodule Prism\n  def self.probe_ok?(source)\n    Prism.parse(source).success?\n  end\nend\n",
        )
        .run_ruby("raise \"prism reopen lost the library\" unless Prism.probe_ok?(\"1 + 1\")\nputs \"prism_ok\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("prism_ok"), "{}", run.stdout);
}
