//! Regression tests for PR #45 compiler fixes:
//! 1. Leading `return if cond; rest` guard rewrite only runs in tail position,
//!    never inside non-tail `if`/`else`/`case`/`begin` branches followed by
//!    more statements.
//! 2. `unwrap_respond_to_inner` recurses into `BeginRescue`, `Return`, `Case`,
//!    `CaseMatch`, and `Let` so `respond_to do |format|` inside `begin/rescue`
//!    or `return respond_to` lowers cleanly.
//! 3. `errors_index` keeps `record.errors.to_a` untouched on `BuildTarget::Ruby`
//!    instead of rewriting it to `.dup` (so CRuby `ErrorMessages#to_a` returns
//!    `Array[String]`).
//! 4. Synthesized `<Resource>Params` classes always define `key?`, `has_key?`,
//!    and `include?` (even when called across helper method boundaries).
//! 5. Methods with non-context-free optional keyword defaults before another
//!    keyword (e.g. `since: NOW - 3.hours, tag: "ok"`) keep keyword parameters
//!    instead of flattening to positional parameters.
//! 6. `computed_partials` dispatches `render local_var, ...` (including guarded
//!    `render local_var, ... if local_var`) when callers pass known String
//!    partial paths through that local.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const GUARD_MODEL: &str = r##"class Article < ApplicationRecord
  def self.non_tail_guard(flag, stop_early)
    val = nil
    if flag
      val = "branch_a"
    else
      return if stop_early
      val = "branch_b"
    end
    "after:#{val.upcase}"
  end

  def self.formatted_errors_via_to_a
    a = new(title: "", body: "short")
    a.valid?
    a.errors.to_a.map { |m| m.delete_suffix(".") }
  end
"##;

const RESCUE_RESPOND_TO_CONTROLLER: &str = r##"class GuardOpsController < ApplicationController
  def update
    attrs = params.expect(article: [:title, :body])
    removed = attrs.delete(:body)
    if params[:early].present?
      return respond_to do |format|
        format.html { render plain: "early:#{describe_attrs(attrs)}:#{removed}" }
        format.json { render json: { early: true, has_title: attrs.key?(:title), has_body: attrs.include?(:body) } }
      end
    end

    begin
      raise StandardError, "boom" if params[:fail].present?
      respond_to do |format|
        format.html { render plain: "ok:#{describe_attrs(attrs)}" }
        format.json { render json: { ok: true, has_title: attrs.has_key?(:title) } }
      end
    rescue StandardError => e
      respond_to do |format|
        format.html { render plain: "rescued:#{e.message}", status: :unprocessable_entity }
        format.json { render json: { error: e.message }, status: :unprocessable_entity }
      end
    end
  end

  def wrapper_page
    @article = Article.new(title: "hello", body: "long enough body text")
    @with_extra = params[:extra].present?
    render template: "articles/wrapper_page"
  end

  private
    def describe_attrs(attrs)
      "title=#{attrs.key?(:title)},body=#{attrs.include?(:body)}"
    end
end
"##;

const EXTRA_PARTIAL: &str = r##"<span class="extra-slot">extra-ok:<%= article.title %></span>
"##;

const WRAPPER_PARTIAL: &str = r##"<% context = local_assigns[:context] %>
<div class="wrapper">
  <%= render context, article: article if context %>
</div>
"##;

const WRAPPER_PAGE: &str = r##"<% if @with_extra %>
  <%= render "articles/wrapper", article: @article, context: "articles/extra_fields" %>
<% else %>
  <%= render "articles/wrapper", article: @article %>
<% end %>
"##;

const TEST_HELPER_SRC: &str = r##"ENV["RAILS_ENV"] ||= "test"
require_relative "../config/environment"
require "rails/test_help"

class ActiveSupport::TestCase
end
"##;

const KWARG_HELPER_TEST: &str = r##"require "test_helper"

class KwargHelperDefaultTest < ActiveSupport::TestCase
  NOW = Time.utc(2026, 11, 19, 21, 0, 0)

  def build_payload(at: NOW, ok_at: NOW, since: NOW - 10_800, tag: "default")
    { "at" => at.utc.iso8601, "ok_at" => ok_at&.utc&.iso8601, "since" => since.utc.iso8601, "tag" => tag }
  end

  test "helper with non-literal keyword default keeps keyword calls working when earlier kwargs are omitted" do
    p1 = build_payload(ok_at: NOW - 3600, tag: "custom")
    assert_equal "2026-11-19T21:00:00Z", p1["at"]
    assert_equal "2026-11-19T20:00:00Z", p1["ok_at"]
    assert_equal "2026-11-19T18:00:00Z", p1["since"]
    assert_equal "custom", p1["tag"]

    p2 = build_payload(at: NOW, ok_at: nil, since: NOW - 1800, tag: "nil-ok")
    assert_nil p2["ok_at"]
    assert_equal "2026-11-19T20:30:00Z", p2["since"]
  end
end
"##;

#[test]
fn non_tail_guard_respond_to_params_key_errors_to_a_and_local_partial() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            GUARD_MODEL,
        )
        .write("app/controllers/guard_ops_controller.rb", RESCUE_RESPOND_TO_CONTROLLER)
        .write("app/views/articles/_extra_fields.html.erb", EXTRA_PARTIAL)
        .write("app/views/articles/_wrapper.html.erb", WRAPPER_PARTIAL)
        .write("app/views/articles/wrapper_page.html.erb", WRAPPER_PAGE)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  patch \"/guard_ops\", to: \"guard_ops#update\"\n  get \"/wrapper_page\", to: \"guard_ops#wrapper_page\"\n",
        )
        .run_ruby(
            r##"
# 1. Non-tail leading guard preserves `return`
raise "expected nil on stop_early" unless Article.non_tail_guard(false, true).nil?
raise "expected after:BRANCH_B" unless Article.non_tail_guard(false, false) == "after:BRANCH_B"
raise "expected after:BRANCH_A" unless Article.non_tail_guard(true, true) == "after:BRANCH_A"

# 2. record.errors.to_a returns Array[String] on BuildTarget::Ruby
msgs = Article.formatted_errors_via_to_a
raise "expected Array[String], got #{msgs.inspect}" unless msgs.is_a?(Array) && msgs.all? { |m| m.is_a?(String) } && msgs.any? { |m| m.include?("Title") }

# 3. respond_to inside begin/rescue and return + Params#key?/has_key?/include?
require_relative "app/controllers/guard_ops_controller"
def call_update(params, format)
  c = GuardOpsController.new
  c.params = params
  c.request_format = format
  ActionController::Current.controller = c
  c.update
  [c.status, c.response_body.to_s]
end

st, body = call_update({ "article" => { "title" => "Hi", "body" => "Dropped" }, "early" => "1" }, :html)
raise "early html failed: #{st} #{body}" unless st == 200 && body == "early:title=true,body=false:Dropped"

st, body = call_update({ "article" => { "title" => "Hi", "body" => "Dropped" }, "early" => "1" }, :json)
raise "early json failed: #{st} #{body}" unless st == 200 && body.include?('"has_title":true') && body.include?('"has_body":false')

st, body = call_update({ "article" => { "title" => "Hi" } }, :html)
raise "ok html failed: #{st} #{body}" unless st == 200 && body == "ok:title=true,body=false"

st, body = call_update({ "article" => { "title" => "Hi" }, "fail" => "1" }, :json)
raise "rescued json failed: #{st} #{body}" unless st == 422 && body.include?('"error":"boom"')

# 4. Local-variable partial dispatch (`render context, f: f if context`)
c1 = GuardOpsController.new
c1.params = {}
ActionController::Current.controller = c1
c1.wrapper_page
html_plain = c1.response_body.to_s
raise "unexpected extra slot when context omitted: #{html_plain}" if html_plain.include?("extra-ok")

c2 = GuardOpsController.new
c2.params = { "extra" => "1" }
ActionController::Current.controller = c2
c2.wrapper_page
html_extra = c2.response_body.to_s
raise "expected extra partial rendered: #{html_extra}" unless html_extra.include?("extra-ok:hello")

puts "pr45_compiler_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "pr45_compiler_ok\n");
}

#[test]
fn test_helper_keeps_keywords_for_non_context_free_defaults() {
    let run = emit_and_run::real_blog()
        .write("test/test_helper.rb", TEST_HELPER_SRC)
        .write("test/models/kwarg_helper_default_test.rb", KWARG_HELPER_TEST)
        .run_test("test/models/kwarg_helper_default_test.rb");
    run.assert_passes();
}
