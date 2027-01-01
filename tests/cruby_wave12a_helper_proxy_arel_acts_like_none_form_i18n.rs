//! Regressions for Wave 12A fixes (CRuby runtime & shared view/i18n lowering):
//! 1. `ActionController::HelperProxy` sets `Thread.current[:__rh_scanning_helper_modules]`
//!    while scanning helper modules and `rh_helper_routes` guards `respond_to?`
//!    probing per `[ctrl.object_id, name]` so `ActionView::TestCase` synthetic
//!    controllers never enter exponential recursion across helper modules while
//!    still allowing nested `helper_method` calls across distinct helpers.
//! 2. `Arel::Nodes::Grouping.new([...])` formats Array arguments as SQL row/tuple
//!    constructors (embedding columns, scalars, and parenthesised subqueries).
//! 3. `Object#acts_like?` is implemented on Ruby-family targets (with standard
//!    `String`/`Time`/`Date`/`DateTime`/`ActiveSupport::TimeWithZone` predicates)
//!    while remaining refused on `check` and non-Ruby targets.
//! 4. Custom app classes defining `def none?` without `def empty?` keep `.none?`
//!    in ERB predicates rather than being rewritten to `.empty?`.
//! 5. `form_with model: record || false, scope: ...` and `form_with model: false`
//!    guard falsy records before reading attributes or checking errors.
//! 6. View `t(...)` calls whose dynamic key may name an opaque YAML value lower
//!    to `I18n.translate_any` without an outer `ActionView::ViewHelpers.raw(...)`
//!    wrap, preserving Arrays/Hashes for iteration while escaping non-`_html`
//!    strings once and escaping non-String values rendered directly in `<%= %>`.
//! 7. View/helper `t("prefix.#{key}", default: "")` lowers via
//!    `I18n.translate_runtime` instead of refusing runtime-tailed defaults.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn wave12a_helper_proxy_arel_acts_like_none_form_and_i18n() {
    let mut overlay = emit_and_run::real_blog()
        .edit(
            "config/application.rb",
            "    # config.time_zone",
            "    config.i18n.available_locales = %i[en es]\n    config.i18n.default_locale = :en\n    config.i18n.fallbacks = [ :en ]\n    # config.time_zone",
        )
        .write(
            "config/locales/en.yml",
            r#"en:
  guide:
    onboarding:
      title: "A & B"
      body_html: "<strong>Bold</strong>"
      tips:
        - "Tip <1>"
        - "Tip & 2"
      tips_html:
        - "<b>%{label}</b>"
        - "<i>Safe</i>"
      hash_items_html:
        - label: "%{label}"
  nav:
    desc:
      home: "Home & Garden"
      rich_html: "<em>Rich</em>"
"#,
        )
        .write(
            "config/locales/es.yml",
            r#"es:
  alt_label: "Alternativa"
  guide:
    onboarding:
      title: "Hola & Mundo"
"#,
        )
        .write(
            "app/lib/custom_filter.rb",
            r#"class CustomFilter
  def initialize(flag)
    @flag = flag
  end

  def none?
    @flag
  end
end
"#,
        )
        .write(
            "app/lib/duck_probe.rb",
            r#"class DuckWidget
  def acts_like_widget?
    true
  end
end

class DuckProbe
  def self.check_all(val)
    [
      val.acts_like?(:time),
      val.acts_like?(:date),
      val.acts_like?(:string),
      val.acts_like?(:widget),
    ]
  end
end
"#,
        )
        .write(
            "app/helpers/alpha_helper.rb",
            r#"module AlphaHelper
  def alpha_tag
    "alpha"
  end

  def outer_ctx
    "outer(#{nested_ctx})"
  end

  def nav_desc(key)
    t("nav.desc.#{key}", default: "fallback")
  end

  def switch_locale_tag(loc)
    I18n.locale = loc.to_sym if loc && !loc.empty?
    :em
  end
end
"#,
        )
        .write(
            "app/helpers/beta_helper.rb",
            r#"module BetaHelper
  def beta_tag
    "beta"
  end

  def inner_ctx
    "inner(#{nested_ctx})"
  end
end
"#,
        )
        .write(
            "app/controllers/wave_controller.rb",
            r#"class WaveController < ApplicationController
  helper_method :nested_ctx

  def nested_ctx
    @ctx_depth = (@ctx_depth || 0) + 1
    if @ctx_depth == 1
      BetaHelper.inner_ctx
    else
      "leaf"
    end
  end

  def show
    @filter = CustomFilter.new(params[:empty] == "1")
    @items = params[:empty] == "1" ? [] : ["one"]
    @section = "onboarding"
    @field = params[:field] || "title"
    @nav_key = params[:nav] || "home"
    @switch_loc = params[:switch_loc]
    if params[:with_entry] == "1"
      @entry = Article.new(title: "Saved Title", body: "Saved Body")
      @entry.errors.add(:title, "is invalid")
    else
      @entry = nil
    end
  end
end
"#,
        )
        .write(
            "app/views/wave/show.html.erb",
            r#"<div id="filter"><% if @filter.none? %>FILTER_EMPTY<% else %>FILTER_FULL<% end %></div>
<div id="items"><% if @items.none? %>ITEMS_EMPTY<% else %>ITEMS_FULL<% end %></div>
<div id="title"><%= t("guide.#{@section}.title") %></div>
<div id="body"><%= t("guide.#{@section}.body_html") %></div>
<div id="dyn_field"><%= t("guide.onboarding.#{@field}") %></div>
<div id="span"><%= content_tag(:span, t("guide.onboarding.#{@field}")) %></div>
<% _rh_ct_tag = "keep" %>
<div id="dyn_tag"><%= content_tag(switch_locale_tag(@switch_loc), t("guide.onboarding.#{@field}")) %></div>
<div id="kept_ct_tag"><%= _rh_ct_tag %></div>
<ul id="tips"><% t("guide.#{@section}.tips").each do |tip| %><li><%= tip %></li><% end %></ul>
<ul id="tips_html"><% t("guide.#{@section}.tips_html", label: "A & B").each do |tip| %><li><%= tip %></li><% end %></ul>
<div id="hash_html"><%= t("guide.#{@section}.hash_items_html", label: "<A>", deep_interpolation: true).first[:label] %></div>
<div id="hash_shallow"><%= t("guide.#{@section}.hash_items_html", other: "x").first[:label] %></div>
<div id="raw_array"><%= t("guide.#{@section}.tips") %></div>
<div id="nav"><%= t("nav.desc.#{@nav_key}", default: "") %></div>
<div id="dyn_form"><%= form_with model: @entry || false, scope: :article, url: "/entries" do |f| %><%= f.text_field :title %><% end %></div>
<div id="lit_false_form"><%= form_with model: false, scope: :entry, url: "/entries" do |f| %><%= f.text_field :title %><% end %></div>
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :articles
  get "/wave", to: "wave#show"
end
"#,
        );

    // Add enough extra helper modules that unguarded HelperProxy <-> rh_helper_routes
    // recursion would explode factorially (8! = 40,320+ cycles -> multi-second/timeout hang).
    for i in 1..=8 {
        overlay = overlay.write(
            &format!("app/helpers/extra_{i}_helper.rb"),
            &format!(
                "module Extra{i}Helper\n  def extra_helper_{i}\n    \"extra_{i}\"\n  end\nend\n"
            ),
        );
    }

    let (emitted, errors) = overlay.emit(roundhouse::project::BuildTarget::Ruby);
    assert!(
        errors.is_empty(),
        "expected clean --target ruby emission without errors, got:\n{}",
        errors.join("\n")
    );
    // Verify `content_tag(:span, t("guide.onboarding.#{@field}"))` and dynamic-tag `content_tag`
    // guard String vs non-String directly on the content_tag_html argument without unconditionally
    // wrapping `I18n.translate_any(..., true, ...)` in a second `html_escape`.
    let wave_view = std::fs::read_to_string(emitted.join("app/views/wave/show.rb")).unwrap();
    assert!(
        !wave_view.contains("content_tag_html(:span, ActionView::ViewHelpers.html_escape(I18n.translate_any"),
        "content_tag must not unconditionally double-escape I18n.translate_any:\n{wave_view}"
    );
    assert!(
        wave_view.contains("content_tag_html(:span, if __rh_t_")
            && wave_view.contains("content_tag_html(_rh_ct_tag_"),
        "expected hoisted is_a?(String) guard directly on content_tag_html arguments with collision-free temp:\n{wave_view}"
    );

    let script = r#"
require_relative "test/test_helper"
require_relative "main"
Dir.glob(File.expand_path("test/fixtures/*.rb", __dir__)).sort.each { |f| require f }

# 1. HelperProxy + ActionView::TestCase synthetic controller non-recursion & nested helper_method
class SampleHelperTest < ActionView::TestCase
  include AlphaHelper
end

tc = SampleHelperTest.new
tc.setup
ctrl = ActionController::Current.controller
t0 = Process.clock_gettime(Process::CLOCK_MONOTONIC)
unknown_on_helper = AlphaHelper.respond_to?(:totally_unknown_method_xyz)
unknown_on_proxy = ctrl.helpers.respond_to?(:totally_unknown_method_xyz)
unknown_on_tc = tc.respond_to?(:totally_unknown_method_xyz)
elapsed = Process.clock_gettime(Process::CLOCK_MONOTONIC) - t0
raise "expected false on helper" if unknown_on_helper
raise "expected false on proxy" if unknown_on_proxy
raise "expected false on tc" if unknown_on_tc
raise "helper lookup took too long: #{elapsed}s" if elapsed > 2.0
raise "expected true for alpha_tag" unless ctrl.helpers.respond_to?(:alpha_tag)
raise "expected true for beta_tag" unless ctrl.helpers.respond_to?(:beta_tag)

wave_ctrl = WaveController.new
ActionController::Current.controller = wave_ctrl
nested = AlphaHelper.outer_ctx
raise "expected nested helper_method reentrancy, got #{nested.inspect}" unless nested == "outer(inner(leaf))"
raise "expected HelperProxy respond_to? for controller helper_method" unless wave_ctrl.helpers.respond_to?(:nested_ctx)
proxy_nested = wave_ctrl.helpers.nested_ctx
raise "expected HelperProxy dispatch for controller helper_method, got #{proxy_nested.inspect}" unless proxy_nested == "leaf"
ActionController::Current.controller = nil

# 2. Arel::Nodes::Grouping tuple SQL
tbl = Article.arel_table
id_sql = tbl[:id].to_sql
title_sql = tbl[:title].to_sql
tuple_sql = Arel::Nodes::Grouping.new([tbl[:id], tbl[:title]]).to_sql
raise "unexpected tuple_sql: #{tuple_sql.inspect}" unless tuple_sql == "(#{id_sql}, #{title_sql})"
in_sql = Arel::Nodes::In.new(
  Arel::Nodes::Grouping.new([tbl[:id], tbl[:title]]),
  Arel.sql("SELECT 1, 'hello'")
).to_sql
raise "unexpected in_sql: #{in_sql.inspect}" unless in_sql == "(#{id_sql}, #{title_sql}) IN (SELECT 1, 'hello')"
scalar_tuple = Arel::Nodes::Grouping.new([tbl[:id], 42, "ok"]).to_sql
raise "unexpected scalar_tuple: #{scalar_tuple.inspect}" unless scalar_tuple == "(#{id_sql}, 42, 'ok')"
subq = tbl.project(tbl[:id])
subq_tuple = Arel::Nodes::Grouping.new([tbl[:id], subq]).to_sql
raise "unexpected subq_tuple: #{subq_tuple.inspect}" unless subq_tuple == "(#{id_sql}, (#{subq.to_sql}))"
single_group = Arel::Nodes::Grouping.new(tbl[:id].eq(7)).to_sql
raise "unexpected single_group: #{single_group.inspect}" unless single_group == "(#{id_sql} = 7)"

# 3. Object#acts_like?
require "date"
raise "Time acts_like?" unless DuckProbe.check_all(Time.now) == [true, false, false, false]
raise "Date acts_like?" unless DuckProbe.check_all(Date.new(2026, 1, 2)) == [false, true, false, false]
raise "DateTime acts_like?" unless DuckProbe.check_all(DateTime.new(2026, 1, 2)) == [true, true, false, false]
raise "String acts_like?" unless DuckProbe.check_all("abc") == [false, false, true, false]
raise "Object acts_like?" unless DuckProbe.check_all(Object.new) == [false, false, false, false]
raise "DuckWidget acts_like?" unless DuckProbe.check_all(DuckWidget.new) == [false, false, false, true]

# 4-7. End-to-end view + helper rendering via dispatch_core
dispatch = lambda do |query|
  status, body, _content_type = Main.dispatch_core(
    {
      "REQUEST_METHOD" => "GET",
      "PATH_INFO" => "/wave",
      "QUERY_STRING" => query,
      "HTTP_HOST" => "example.com"
    },
    ""
  )
  html = body.respond_to?(:join) ? body.join : body.to_s
  raise "expected 200 for #{query.inspect}, got #{status}: #{html}" unless status == 200
  html
end

html_empty = dispatch.call("empty=1&nav=home&field=title")
raise "custom none? true failed: #{html_empty}" unless html_empty.include?('<div id="filter">FILTER_EMPTY</div>')
raise "array none? true failed: #{html_empty}" unless html_empty.include?('<div id="items">ITEMS_EMPTY</div>')
raise "translate_any single escape failed: #{html_empty}" unless html_empty.include?('<div id="title">A &amp; B</div>')
raise "translate_any dyn_field single escape failed: #{html_empty}" unless html_empty.include?('<div id="dyn_field">A &amp; B</div>')
raise "translate_any _html failed: #{html_empty}" unless html_empty.include?('<div id="body"><strong>Bold</strong></div>')
raise "translate_any inside content_tag double-escaped: #{html_empty}" unless html_empty.include?('<div id="span"><span>A &amp; B</span></div>')
raise "translate_any array iteration failed: #{html_empty}" unless html_empty.include?('<ul id="tips"><li>Tip &lt;1&gt;</li><li>Tip &amp; 2</li></ul>')
raise "translate_any _html array items must stay html-safe with escaped interpolation: #{html_empty}" unless html_empty.include?('<ul id="tips_html"><li><b>A &amp; B</b></li><li><i>Safe</i></li></ul>')
raise "translate_any _html hash leaf with deep_interpolation must stay single-escaped: #{html_empty}" unless html_empty.include?('<div id="hash_html">&lt;A&gt;</div>')
raise "translate_any _html hash leaf without deep_interpolation must stay uninterpolated: #{html_empty}" unless html_empty.include?('<div id="hash_shallow">%{label}</div>')
raise "template local _rh_ct_tag must not be overwritten by hoisted content_tag temp: #{html_empty}" unless html_empty.include?('<div id="kept_ct_tag">keep</div>')
raw_array_match = html_empty[/<div id="raw_array">(.*?)<\/div>/m, 1]
raise "translate_any direct array must render escaped array content, got #{raw_array_match.inspect}" unless raw_array_match == '[&quot;Tip &lt;1&gt;&quot;, &quot;Tip &amp; 2&quot;]'
raise "runtime tail default hit failed: #{html_empty}" unless html_empty.include?('<div id="nav">Home &amp; Garden</div>')
raise "falsy form_with failed: #{html_empty}" unless html_empty.include?('name="article[title]"') && html_empty.include?('name="entry[title]"')
raise "falsy form_with must not wrap errors: #{html_empty}" if html_empty.include?('field_with_errors')

# Dispatch with field=tips to verify content_tag escapes non-String translate_any output inside the span.
html_tips_span = dispatch.call("empty=1&nav=home&field=tips")
span_tips_match = html_tips_span[/<div id="span"><span>(.*?)<\/span><\/div>/m, 1]
raise "content_tag must escape non-String translate_any output, got #{span_tips_match.inspect}" unless span_tips_match == '[&quot;Tip &lt;1&gt;&quot;, &quot;Tip &amp; 2&quot;]'

# Dispatch with dynamic tag-name helper switching I18n.locale to verify left-to-right eval order
# before translate_any AND fallback-locale `_html` array safety marking (`es` -> `en`).
begin
  html_es = dispatch.call("empty=1&nav=home&field=title&switch_loc=es")
  raise "dynamic content_tag tag-name must evaluate before translate_any: #{html_es}" unless html_es.include?('<div id="dyn_tag"><em>Hola &amp; Mundo</em></div>')
  raise "fallback locale _html array must preserve html-safe items with escaped interpolation: #{html_es}" unless html_es.include?('<ul id="tips_html"><li><b>A &amp; B</b></li><li><i>Safe</i></li></ul>')
ensure
  I18n.locale = :en
end

html_miss = dispatch.call("empty=0&nav=unknown&with_entry=1&field=body_html")
raise "custom none? false failed: #{html_miss}" unless html_miss.include?('<div id="filter">FILTER_FULL</div>')
raise "array none? false failed: #{html_miss}" unless html_miss.include?('<div id="items">ITEMS_FULL</div>')
raise "translate_any dyn_field _html failed: #{html_miss}" unless html_miss.include?('<div id="dyn_field"><strong>Bold</strong></div>')
raise "translate_any dyn_field _html in content_tag failed: #{html_miss}" unless html_miss.include?('<div id="span"><span><strong>Bold</strong></span></div>')
raise "runtime tail default miss failed: #{html_miss}" unless html_miss.include?('<div id="nav"></div>')
raise "truthy form_with value missing: #{html_miss}" unless html_miss.include?('value="Saved Title"')
raise "truthy form_with error wrapper missing: #{html_miss}" unless html_miss.include?('field_with_errors')

html_rich = dispatch.call("empty=0&nav=rich_html")
raise "runtime tail default _html failed: #{html_rich}" unless html_rich.include?('<div id="nav"><em>Rich</em></div>')

# Helper runtime tail default (`t` in a view helper uses ActionView HTML escaping)
nav_hit = AlphaHelper.nav_desc("home")
raise "helper hit failed: #{nav_hit.inspect}" unless nav_hit == "Home &amp; Garden"
nav_rich = AlphaHelper.nav_desc("rich_html")
raise "helper rich_html failed: #{nav_rich.inspect}" unless nav_rich == "<em>Rich</em>"
nav_miss = AlphaHelper.nav_desc("missing")
raise "helper fallback failed: #{nav_miss.inspect}" unless nav_miss == "fallback"

# Non-view lookup order: symbolic default takes precedence over fallback-locale structured values,
# while an unresolved symbolic default still falls through to the fallback-locale array.
sym_win = I18n.translate_runtime("guide.onboarding.tips", { locale: :es, default: :alt_label }, "", false, false)
raise "non-view symbolic default must beat fallback-locale array, got #{sym_win.inspect}" unless sym_win == "Alternativa"
fb_arr = I18n.translate_runtime("guide.onboarding.tips", { locale: :es, default: :nonexistent_alt }, "", false, false)
raise "non-view missing symbolic default must fall back to fallback-locale array, got #{fb_arr.inspect}" unless fb_arr == ["Tip <1>", "Tip & 2"]

puts "WAVE12A_OK"
"#;

    let script_path = emitted.join("wave12a_probe.rb");
    std::fs::write(&script_path, script).unwrap();
    let out = std::process::Command::new("ruby")
        .current_dir(&emitted)
        .arg(&script_path)
        .output()
        .expect("run ruby probe");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("WAVE12A_OK"),
        "ruby probe failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
}
