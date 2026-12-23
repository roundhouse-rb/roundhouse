//! Integration coverage for:
//! 1. Concern-flattened `__super_<name>` methods chaining `super` to the
//!    enclosing class's superclass (without infinite recursion on subclasses).
//! 2. `form_with` / `fields_for` runtime `FormBuilder` defaulting
//!    `allow_method_names_outside_object: true` (matching Rails 8.1).
//! 3. `Object` / `BasicObject` receivers never folding `present?` / `blank?`
//!    to `NeverBlank` (e.g. `UNCHANGED = Object.new.freeze` sentinel defaults).
//! 4. Test-module keyword-arg positional lowering covering `self.class.*`
//!    class helpers, constants, and carried support modules.
//! 5. CRuby runtime parity: `<col>_change_to_be_saved` / `<col>_previous_change`,
//!    `Relation#first(n)` / `#last(n)`, `Rails::MemoryStore#read_multi` /
//!    `#write_multi` / `#fetch_multi`, `Turbo::StreamsChannel.signed_stream_name`,
//!    ActiveSupport `#as_json` core_ext, and `ActionController::Parameters`.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const CONCERN_TRACE: &str = r##"module TraceSuper
  extend ActiveSupport::Concern

  private

  def trace_chain(label)
    "concern(#{label})->#{super}"
  end
end
"##;

const APP_CONTROLLER_EDIT_FROM: &str = "class ApplicationController < ActionController::Base\n";
const APP_CONTROLLER_EDIT_TO: &str = r##"class ApplicationController < ActionController::Base
  private

  def trace_chain(label)
    "base(#{label})"
  end
"##;

const SUPER_CONTROLLER: &str = r##"class SuperProbesController < ApplicationController
  include TraceSuper

  def show
    render plain: trace_chain("ok")
  end

  private

  def trace_chain(label)
    "ctrl(#{label})->#{super}"
  end
end
"##;

const SUB_SUPER_CONTROLLER: &str = r##"class SubSuperProbesController < SuperProbesController
  def show
    render plain: "sub:#{trace_chain("child")}"
  end
end
"##;

const SENTINEL_MODEL: &str = r##"class SentinelProbe
  UNCHANGED = Object.new.freeze

  def self.check(parent: UNCHANGED)
    return :unchanged if parent.equal?(UNCHANGED)
    parent.present? ? :present : :blank
  end
end
"##;

const CUSTOM_BUILDER: &str = r##"class OutsideFieldBuilder < ActionView::Helpers::FormBuilder
  def outside_hidden(field)
    hidden_field(field)
  end
end
"##;

const FORM_CONTROLLER: &str = r##"class OutsideFormsController < ApplicationController
  def show
    @article = Article.new(title: "Hello")
  end
end
"##;

const FORM_VIEW: &str = r##"<%= form_with model: @article, url: "/outside_form", builder: OutsideFieldBuilder do |f| %>
  <%= f.outside_hidden :screen_url %>
<% end %>
"##;

const SUPPORT_HELPER: &str = r##"module SupportFactory
  def make_via_support(title)
    build_pair(title, tag: "from-support")
  end
end
"##;

const KWARG_TEST: &str = r##"require "test_helper"
require_relative "../support/support_factory"

class KwargCoverageTest < ActiveSupport::TestCase
  include SupportFactory

  def self.pack_header(machine = 62, bits: 2)
    "#{machine}:#{bits}"
  end

  def build_pair(title, kind: "default", tag: "none")
    "#{title}|#{kind}|#{tag}"
  end

  test "class helpers and support modules rewrite keyword args" do
    assert_equal "62:2", self.class.pack_header
    assert_equal "62:1", self.class.pack_header(bits: 1)
    assert_equal "183:2", KwargCoverageTest.pack_header(183)
    assert_equal "183:1", KwargCoverageTest.pack_header(183, bits: 1)
    assert_equal "a|default|from-support", make_via_support("a")
  end
end
"##;

const SCRIPT: &str = r##"
def get(path)
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "" }, StringIO.new, out)
  out.string
end

# 1. Concern-flattened __super_* chaining to superclass & subclass without recursion
r1 = get("/super_probe")
raise "expected super chain, got: #{r1}" unless r1.include?("ctrl(ok)->concern(ok)->base(ok)")

r2 = get("/sub_super_probe")
raise "expected subclass super chain, got: #{r2}" unless r2.include?("sub:ctrl(child)->concern(child)->base(child)")

# 2. form_with runtime FormBuilder allows fields outside the model object
r3 = get("/outside_form")
raise "expected hidden input for screen_url, got: #{r3}" unless r3.include?('name="article[screen_url]"')

# 3. Object sentinel default does not fold `parent.present?` to true
raise "expected :unchanged" unless SentinelProbe.check == :unchanged
raise "expected :present" unless SentinelProbe.check(parent: "alpha") == :present
raise "expected :blank for nil" unless SentinelProbe.check(parent: nil) == :blank
raise "expected :blank for empty" unless SentinelProbe.check(parent: "") == :blank
raise "expected :blank for spaces" unless SentinelProbe.check(parent: "   ") == :blank

# 4. Dirty `<col>_change_to_be_saved` & `<col>_previous_change`
a1 = Article.create!(title: "First", body: "long enough body 1")
a2 = Article.create!(title: "Second", body: "long enough body 2")
a3 = Article.create!(title: "Third", body: "long enough body 3")
a1.title = "First Edited"
raise "expected title_change_to_be_saved, got #{a1.title_change_to_be_saved.inspect}" unless a1.title_change_to_be_saved == ["First", "First Edited"]
a1.save!
raise "expected title_previous_change, got #{a1.title_previous_change.inspect}" unless a1.title_previous_change == ["First", "First Edited"]
raise "expected nil after save" unless a1.title_change_to_be_saved.nil?

# 5. Relation#first(n) and Relation#last(n)
first_two = Article.order(:id).first(2).map(&:title)
last_two = Article.order(:id).last(2).map(&:title)
raise "expected first(2), got #{first_two.inspect}" unless first_two == ["First Edited", "Second"]
raise "expected last(2), got #{last_two.inspect}" unless last_two == ["Second", "Third"]
raise "expected first() scalar" unless Article.order(:id).first.title == "First Edited"
raise "expected last() scalar" unless Article.order(:id).last.title == "Third"

# 6. Rails::MemoryStore#read_multi / write_multi / fetch_multi
Rails.cache.clear
Rails.cache.write_multi({ "k1" => "v1", "k_nil" => nil }, expires_in: 60)
got = Rails.cache.read_multi("k1", "k_nil", "missing")
raise "expected read_multi with cached nil and omitted miss, got #{got.inspect}" unless got == { "k1" => "v1", "k_nil" => nil }
fetched = Rails.cache.fetch_multi("k1", "k2") { |k| "computed:#{k}" }
raise "expected fetch_multi, got #{fetched.inspect}" unless fetched == { "k1" => "v1", "k2" => "computed:k2" }
raise "expected k2 cached" unless Rails.cache.read("k2") == "computed:k2"

# 7. Turbo::StreamsChannel class methods
signed = Turbo::StreamsChannel.signed_stream_name([a1, :updates])
expected_name = Turbo::StreamsChannel.stream_name_from([a1, :updates])
verified = Turbo::StreamsChannel.verified_stream_name(signed)
raise "expected verified stream name #{expected_name.inspect}, got #{verified.inspect}" unless verified == expected_name
raise "expected tampered stream nil" unless Turbo::StreamsChannel.verified_stream_name("#{signed}x").nil?

# 8. ActiveSupport #as_json core_ext
t = Time.utc(2026, 5, 6, 7, 8, 9, 123_000)
d = Date.new(2026, 5, 6)
payload = { a: 1, b: :sym, c: [t, d, nil, true], drop: "x" }.as_json(except: [:drop])
raise "unexpected Hash#as_json: #{payload.inspect}" unless payload == { "a" => 1, "b" => "sym", "c" => [t.as_json, "2026-05-06", nil, true] }

# 9. ActionController::Parameters
p_obj = ActionController::Parameters.new("x" => "1", "nested" => { "y" => "2" })
raise "Parameters must not be a Hash" if p_obj.is_a?(Hash)
raise "expected unpermitted" if p_obj.permitted?
raise "expected dig" unless p_obj.dig(:nested, :y) == "2"
permitted = p_obj.permit(:x)
raise "expected permitted" unless permitted.permitted?
raise "expected to_h" unless permitted.to_h == { "x" => "1" }
raise "expected as_json" unless p_obj.as_json == { "x" => "1", "nested" => { "y" => "2" } }
refused = begin
  ActionController::Parameters.new(name: "Ada").permit(:name).merge(ActionController::Parameters.new(admin: true))
  nil
rescue RuntimeError => e
  e.message
end
raise "an operand not permitted was merged: #{refused.inspect}" unless refused.to_s.include?("unpermitted")
both = ActionController::Parameters.new(name: "Ada").permit(:name).merge(ActionController::Parameters.new(age: 3).permit(:age)).to_h
raise "permitted operands #{both.inspect}" unless both == { "name" => "Ada", "age" => 3 }
merged = ActionController::Parameters.new(name: "Ada").permit(:name).merge(active: true)
raise "expected merge to keep permitted" unless merged.permitted? && merged.to_h == { "name" => "Ada", "active" => true }
nested_arr = ActionController::Parameters.new(items: [{ name: "A", admin: true }]).permit(items: [:name]).to_h
raise "expected nested array permit, got #{nested_arr.inspect}" unless nested_arr == { "items" => [{ "name" => "A" }] }
ts = Time.utc(2026, 5, 6)
dt = Date.new(2026, 5, 6)
scalar_dates = ActionController::Parameters.new(at: ts, on: dt).permit(:at, :on).to_h
raise "expected Time/Date permitted scalars, got #{scalar_dates.inspect}" unless scalar_dates == { "at" => ts, "on" => dt }

puts "cruby_wave8_ok"
"##;

#[test]
fn cruby_concern_super_form_with_blank_object_and_runtime_parity() {
    let run = emit_and_run::real_blog()
        .write("app/controllers/concerns/trace_super.rb", CONCERN_TRACE)
        .edit(
            "app/controllers/application_controller.rb",
            APP_CONTROLLER_EDIT_FROM,
            APP_CONTROLLER_EDIT_TO,
        )
        .write("app/controllers/super_probes_controller.rb", SUPER_CONTROLLER)
        .write("app/controllers/sub_super_probes_controller.rb", SUB_SUPER_CONTROLLER)
        .write("app/models/sentinel_probe.rb", SENTINEL_MODEL)
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n  def dirty_pairs\n    [title_change_to_be_saved, title_previous_change]\n  end\n",
        )
        .write("app/helpers/outside_field_builder.rb", CUSTOM_BUILDER)
        .write("app/controllers/outside_forms_controller.rb", FORM_CONTROLLER)
        .write("app/views/outside_forms/show.html.erb", FORM_VIEW)
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"/super_probe\", to: \"super_probes#show\"\n  get \"/sub_super_probe\", to: \"sub_super_probes#show\"\n  get \"/outside_form\", to: \"outside_forms#show\"\n",
        )
        .run_ruby(SCRIPT);

    run.assert_passes();
    assert!(run.stdout.contains("cruby_wave8_ok"), "stdout:\n{}\nstderr:\n{}", run.stdout, run.stderr);
}

#[test]
fn test_module_helper_kwargs_cover_class_helpers_constants_and_support_modules() {
    let run = emit_and_run::real_blog()
        .write("test/support/support_factory.rb", SUPPORT_HELPER)
        .write("test/models/kwarg_coverage_test.rb", KWARG_TEST)
        .run_test("test/models/kwarg_coverage_test.rb");

    run.assert_passes();
}
