//! A key into a plain `Hash[String, _]` is emitted as written.
//!
//! The signature says `Hash[String, untyped]`, but at run time the Hash
//! is whatever the caller passed. Indexing it with a Symbol key misses
//! the String entry natively. Coercing the key with `.to_s` (the params
//! store's indifferent access) read `"x"`'s value for `:x`.
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const CONFIG: &str = "Rails.application.configure do\n  config.eager_load = false\nend\n";

const LOOKUP: &str = r#"module Lookup
  #: (Hash[String, untyped], Array[untyped]) -> Array[untyped]
  def self.pick(values, keys)
    keys.map { |key| values[key] }
  end
end
"#;

#[test]
fn a_symbol_key_into_a_string_typed_hash_reads_its_own_entry() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("lib/lookup.rb", LOOKUP)
        .run_ruby("p Lookup.pick({ \"x\" => 1, x: 2 }, [\"x\", :x, :y])\n");
    run.assert_passes();
    assert_eq!(run.stdout, "[1, 2, nil]\n");
}

/// A request's params value is String-keyed at run time whatever the
/// key's static type, so an untyped key that holds a Symbol still reads
/// its entry there: the narrowing above is for a plain Hash only.
#[test]
fn an_untyped_symbol_key_into_params_still_reads_the_string_entry() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/widgets\", to: \"widgets#index\"\nend\n",
        )
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  def index
    head :ok
  end

  private

  def read(name)
    params[name]
  end
end
"#,
        )
        .run_ruby(
            r#"
require_relative "app/controllers/widgets_controller"

controller = WidgetsController.new
controller.params = { "label" => "hit" }
p [controller.send(:read, :label), controller.send(:read, "label"), controller.send(:read, :other)]
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "[\"hit\", \"hit\", nil]\n");
}

#[test]
fn a_symbol_literal_key_into_a_string_typed_hash_reads_its_own_entry() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n")
        .write(
            "app/services/scope_reader.rb",
            r#"class ScopeReader
  def self.from_json
    normalize({ "read" => ["a"] })
  end

  def self.normalize(scope)
    { read: scope[:read] || scope["read"], write: scope[:write] || scope["write"] }
  end
end
"#,
        )
        .run_ruby(
            r#"p ScopeReader.normalize({ read: ["items"], write: ["logs"] })
p ScopeReader.normalize({ "read" => ["views"], "write" => [] })
"#,
        );
    run.assert_passes();
    assert_eq!(
        run.stdout,
        "{read: [\"items\"], write: [\"logs\"]}\n{read: [\"views\"], write: []}\n"
    );
}

#[test]
fn params_key_predicate_coerces_dynamic_symbol_and_parameters_check_lowers() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  post \"/widgets\", to: \"widgets#create\"\nend\n",
        )
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  LIST_KEYS = %i[viewers editors admins].freeze

  def create
    lists = LIST_KEYS.index_with { |name| params[name] }.select { |name, _| params.key?(name) }
    row = clean_fields(params[:row])
    render json: { lists: lists, row: row }
  end

  private

  def clean_fields(raw)
    raw = raw.to_unsafe_h if raw.is_a?(ActionController::Parameters)
    raw.is_a?(Hash) ? raw : nil
  end
end
"#,
        )
        .run_ruby(
            r#"
require_relative "app/controllers/widgets_controller"

controller = WidgetsController.new
controller.params = { "viewers" => ["a@b.c"], "row" => { "col" => "val" } }
controller.create
puts controller.response_body
"#,
        );
    run.assert_passes();
    assert_eq!(
        run.stdout.trim(),
        r#"{"lists":{"viewers":["a@b.c"]},"row":{"col":"val"}}"#
    );
}

#[test]
fn autoloaded_nested_module_file_emits_after_canonical_class_file_defining_its_constants() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n")
        .write(
            "app/services/deployer/call_log.rb",
            r#"class Deployer
  module CallLog
    ERRORS = {
      TokenInvalid => "token_invalid",
      BadArchive => "bad_archive"
    }.freeze

    def self.label(err)
      ERRORS.find { |klass, _| err.is_a?(klass) }&.last || "other"
    end
  end
end
"#,
        )
        .write(
            "app/services/deployer.rb",
            r#"class Deployer
  class Error < StandardError; end
  class TokenInvalid < Error; end
  class BadArchive < Error; end

  def self.tag_error
    CallLog.label(TokenInvalid.new("nope"))
  end
end
"#,
        )
        .run_ruby("puts Deployer.tag_error\n");
    run.assert_passes();
    assert_eq!(run.stdout, "token_invalid\n");
}

#[test]
fn params_to_unsafe_h_service_ivar_and_mixed_helper_preserve_rails_semantics() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  post \"/widgets\", to: \"widgets#create\"\nend\n",
        )
        .write(
            "app/services/symbol_params_service.rb",
            r#"class SymbolParamsService
  def initialize
    @params = { read: "ok" }
  end

  def read_val
    @params[:read]
  end

  def self.extract_col(raw)
    if raw.is_a?(ActionController::Parameters)
      raw.fetch(:col)
    else
      raw.fetch(:col, "fallback")
    end
  end

  def self.nil_to_unsafe(flag)
    raw = flag ? ActionController::Parameters.new({ "a" => "b" }) : nil
    raw.to_unsafe_hash
  end

  def self.nil_key_check(flag)
    raw = flag ? ActionController::Parameters.new({ "a" => "b" }) : nil
    raw.key?(:a)
  end
end
"#,
        )
        .write(
            "app/services/a_split_owner.rb",
            r#"class SplitOwner
  LATER = 7
  def self.ready
    42
  end
end
"#,
        )
        .write(
            "app/services/split_owner.rb",
            r#"class SplitOwner
  FROM_METHOD = SplitOwner.ready
  def self.build(x = LATER, y)
    x + y
  end
  FROM_TRAILING_REQ = build(1)
  def self.two_calls(x = LATER)
    x
  end
  FROM_SECOND_CALL = two_calls(10) + two_calls()
  GUARDED_OTHER = defined?(::Integer) ? LATER : 0
  STORED_PROC = ::Proc.new { 99 }
end
"#,
        )
        .write(
            "app/services/same_file_owner.rb",
            r#"class SameFileOwner
  VALUE = defined?(LATER) ? LATER : 1
  def self.build(x = LATER)
    x
  end
  BUILT = build(10)
end
class SameFileOwner
  LATER = 2
  SECOND = SameFileOwner.build(20)
end
"#,
        )
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  DEGREES = { editor: :editor_col, reader: :reader_col }.freeze

  def create
    raw = params.to_unsafe_h
    has_int_key = params.key?(1)
    has_str_key = params.key?("1")
    from_params = SymbolParamsService.extract_col(params[:nested])
    from_sym_hash = SymbolParamsService.extract_col({ col: "sym" })
    scopes = params[:db_scope]
    degree_enabled = DEGREES.keys.to_h do |degree|
      fields = scopes[degree] if scopes.respond_to?(:key?)
      [degree, fields.respond_to?(:key?) && fields[:enabled] == "1"]
    end
    render json: {
      raw_label: raw[:label],
      has_int_key: has_int_key,
      has_str_key: has_str_key,
      from_params: from_params,
      from_sym_hash: from_sym_hash,
      degree_enabled: degree_enabled
    }
  end
end
"#,
        )
        .run_ruby(
            r#"
require_relative "app/controllers/widgets_controller"

raise "service @params broken" unless SymbolParamsService.new.read_val == "ok"
raise "same-file defined? broken" unless SameFileOwner::VALUE == 1
raise "same-file default broken" unless SameFileOwner::BUILT == 10 && SameFileOwner::SECOND == 20
raise "cross-file method dep broken" unless SplitOwner::FROM_METHOD == 42
raise "trailing required default dep broken" unless SplitOwner::FROM_TRAILING_REQ == 8
raise "second-call default dep broken" unless SplitOwner::FROM_SECOND_CALL == 17
raise "unrelated guarded const dep broken" unless SplitOwner::GUARDED_OTHER == 7
raise "rooted ::Proc.new broken" unless SplitOwner::STORED_PROC.call == 99

nil_raised = false
begin
  SymbolParamsService.nil_to_unsafe(false)
rescue NoMethodError
  nil_raised = true
end
raise "nil.to_unsafe_hash should raise NoMethodError" unless nil_raised

nil_key_raised = false
begin
  SymbolParamsService.nil_key_check(false)
rescue NoMethodError
  nil_key_raised = true
end
raise "nil.key?(:a) should raise NoMethodError" unless nil_key_raised

controller = WidgetsController.new
controller.params = {
  "label" => "hi",
  "1" => "one",
  "nested" => { "col" => "from_req" },
  "db_scope" => { "editor" => { "enabled" => "1" } }
}
controller.create
puts controller.response_body
"#,
        );
    run.assert_passes();
    assert_eq!(
        run.stdout.trim(),
        r#"{"raw_label":"hi","has_int_key":false,"has_str_key":true,"from_params":"from_req","from_sym_hash":"sym","degree_enabled":{"editor":true,"reader":false}}"#
    );
}

#[test]
fn coderabbit_params_and_opening_order_regressions_run_under_ruby() {
    let run = emit_and_run::empty_app()
        .write("config/environments/development.rb", CONFIG)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  post \"/checks\", to: \"checks#create\"\nend\n",
        )
        .write(
            "app/services/param_edge_service.rb",
            r#"class ParamEdgeService
  #: (Hash[String, untyped], untyped) -> untyped
  def self.read_named_params(params, key)
    params[key]
  end

  def self.copy_unsafe
    raw = ActionController::Parameters.new({ "x" => "a", "nested" => { "arr" => [1] } })
    copy = raw.to_unsafe_hash
    copy[:x] = "b"
    copy[:nested][:arr] << 2
    [raw[:x], copy[:x], raw[:nested][:arr].length, copy[:nested][:arr].length]
  end

  def self.dynamic_nil_read(flag, key)
    raw = flag ? ActionController::Parameters.new({ "x" => "a" }) : (flag == false ? nil : "abc")
    raw[key]
  end

  def self.dynamic_nil_delete(flag, key)
    raw = flag ? ActionController::Parameters.new({ "x" => "a" }) : (flag == false ? nil : "abc")
    raw.delete(key)
  end

  def self.splat_on_union(flag, keys)
    raw = flag ? ActionController::Parameters.new({ "x" => "a" }) : "abc"
    raw[*keys]
  end

  def self.cond_recv_key(flag)
    raw = ActionController::Parameters.new({ "x" => "a" })
    (raw if flag).key?("x")
  end
end
"#,
        )
        .write(
            "app/controllers/checks_controller.rb",
            r#"class ChecksController < ApplicationController
  def create
    s = params[:str_val]
    keys = [0, 1]
    sliced = (params[:use_nil] == "1" ? nil : s)[*keys]
    render plain: sliced.to_s
  end
end
"#,
        )
        .write(
            "app/services/a_rel_owner.rb",
            "class RelOwner\n  Options = ::Math\nend\n",
        )
        .write(
            "app/services/rel_owner.rb",
            "class RelOwner\n  VALUE = Options::PI\nend\n",
        )
        .write(
            "app/services/a_probe_owner.rb",
            "class ProbeOwner\n  Object = 7\nend\n",
        )
        .write(
            "app/services/probe_owner.rb",
            "class ProbeOwner\n  VALUE = defined?(::Object) ? Object : nil\nend\n",
        )
        .write(
            "app/services/a_lambda_owner.rb",
            "class LambdaOwner\n  SEED = 3\nend\n",
        )
        .write(
            "app/services/lambda_owner.rb",
            "class LambdaOwner\n  @ready = true\n  V1 = (->(x = LATER) { x }).call(1)\n  V2 = (->(x) { SEED + x }).===(2)\nend\n",
        )
        .write(
            "app/services/zz_lambda_owner.rb",
            "class LambdaOwner\n  LATER = 99\n  READY_AT_LOAD = @ready\nend\n",
        )
        .write(
            "app/services/a_nested_owner.rb",
            "class NestedOwner\n  X = 9\nend\n",
        )
        .write(
            "app/services/nested_owner.rb",
            "class NestedOwner\n  class Log\n    def self.val\n      X\n    end\n  end\n  @value = Log.val\n  def self.value = @value\nend\n",
        )
        .write(
            "app/services/a_init_owner.rb",
            "class InitOwner\n  SEED = 11\nend\n",
        )
        .write(
            "app/services/init_owner.rb",
            "class InitOwner\n  def self.new(flag)\n    super()\n  end\n  def initialize(x = SEED)\n    @x = x\n  end\n  def x = @x\n  INSTANCE = new(true)\nend\n",
        )
        .write(
            "app/services/a_guard_owner.rb",
            "class GuardOwner\n  X = 13\nend\n",
        )
        .write(
            "app/services/guard_owner.rb",
            "class GuardOwner\n  def self.read\n    X\n  end\n  @before = defined?(X) ? read() : 0\n  @after = read()\n  def self.after = @after\nend\n",
        )
        .write(
            "app/services/a_stall_owner.rb",
            "class StallOwner\n  X = 4\n  def self.enabled? = false\n  @unused = enabled? && Y\nend\n",
        )
        .write(
            "app/services/stall_owner.rb",
            "class StallOwner\n  @result = X\n  Y = 2\n  def self.result = @result\nend\n",
        )
        .write(
            "app/services/a_ivar_owner.rb",
            "class IvarOwner\n  @seed = 4\nend\n",
        )
        .write(
            "app/services/ivar_owner.rb",
            "class IvarOwner\n  VALUE = @seed\nend\n",
        )
        .write(
            "app/services/a_block_owner.rb",
            "class BlockOwner\n  SEED = 3\nend\n",
        )
        .write(
            "app/services/block_owner.rb",
            "class BlockOwner\n  @value = [1].map { |x, y = SEED| y }\n  def self.value = @value\nend\n",
        )
        .write(
            "app/services/a_sup_owner.rb",
            "class SupOwner < String\nend\n",
        )
        .write(
            "app/services/sup_owner.rb",
            "class SupOwner\n  TAG = :ok\nend\n",
        )
        .write(
            "app/services/a_mode_owner.rb",
            "class ModeOwner\n  MODE = 1\nend\n",
        )
        .write(
            "app/services/mode_owner.rb",
            "class ModeOwner\n  MODE = 2\nend\n",
        )
        .write(
            "app/services/a_cb_owner.rb",
            "class CbOwner\n  SEED = 3\nend\n",
        )
        .write(
            "app/services/cb_owner.rb",
            "class CbOwner\n  def self.singleton_method_added(name)\n    @seen = SEED if name == :ready\n  end\n  def self.ready\n    true\n  end\n  def self.seen = @seen\nend\n",
        )
        .write(
            "app/services/a_cd_owner.rb",
            "class CdOwner\n  SEED = 3\nend\n",
        )
        .write(
            "app/services/cd_owner.rb",
            "class CdOwner\n  def self.const_defined?(name)\n    SEED > 0\n  end\n  @val = const_defined?(:X) ? 1 : 0\n  def self.val = @val\nend\n",
        )
        .write(
            "app/services/kw_owner.rb",
            "class KwOwner\n  def self.ready = true\n  def self.build(x = SEED)\n    x\n  end\n  GOT = build(**{ key: 1 })\nend\n",
        )
        .write(
            "app/services/zz_kw_owner.rb",
            "class KwOwner\n  SEED = 99\n  READY_AT_LOAD = respond_to?(:ready)\nend\n",
        )
        .run_ruby(
            r#"
require_relative "app/controllers/checks_controller"

# Part A regressions
raise "named params local broken" unless ParamEdgeService.read_named_params({ "x" => 1, x: 2 }, :x) == 2
raise "to_unsafe_hash aliased" unless ParamEdgeService.copy_unsafe == ["a", "b", 1, 2]
raise "splat on union broken" unless ParamEdgeService.splat_on_union(false, [0, 1]) == "a"
raise "cond recv key? broken" unless ParamEdgeService.cond_recv_key(true) == true

nil_read_raised = false
begin
  ParamEdgeService.dynamic_nil_read(false, :x)
rescue NoMethodError
  nil_read_raised = true
end
raise "nil dynamic read should raise" unless nil_read_raised

nil_del_raised = false
begin
  ParamEdgeService.dynamic_nil_delete(false, :x)
rescue NoMethodError
  nil_del_raised = true
end
raise "nil dynamic delete should raise" unless nil_del_raised

ctrl = ChecksController.new
ctrl.params = { "str_val" => "abc" }
ctrl.create
raise "controller splat index broken: #{ctrl.response_body.inspect}" unless ctrl.response_body == "a"

# Part B regressions
raise "rel path broken" unless RelOwner::VALUE == ::Math::PI
raise "probe root vs lexical broken" unless ProbeOwner::VALUE == 7
raise "lambda defaults / === broken" unless LambdaOwner::V1 == 1 && LambdaOwner::V2 == 5 && LambdaOwner::READY_AT_LOAD == true
raise "nested class load call broken" unless NestedOwner.value == 9
raise "init super() forwarding broken" unless InitOwner::INSTANCE.x == 11
raise "guard revisit broken" unless GuardOwner.after == 13
raise "stall fallback broken" unless StallOwner.result == 4
raise "class ivar order broken" unless IvarOwner::VALUE == 4
raise "block default broken" unless BlockOwner.value == [3]
raise "superclass opening order broken" unless SupOwner.superclass == String && SupOwner::TAG == :ok
raise "same const write order broken" unless ModeOwner::MODE == 2
raise "callback dep broken" unless CbOwner.seen == 3
raise "overridden const_defined? broken" unless CdOwner.val == 1
raise "nonempty kw splat positional broken" unless KwOwner::GOT == { key: 1 } && KwOwner::READY_AT_LOAD == true

puts "ALL_2645_REGRESSIONS_OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ALL_2645_REGRESSIONS_OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn coderabbit_pass2_openings_and_params_regressions() {
    // Build a 14-level cyclic double-call graph (2^14 = 16,384 paths if exponential)
    // to prove opening analysis bounds traversal per (method, guard) instead of blowing up.
    let mut cyc_src = String::from("class CycOwner\n");
    for i in 0..14 {
        cyc_src.push_str(&format!(
            "  def self.m{i}(flag)\n    m{n}(flag) if flag\n    m{n}(flag) if flag\n  end\n",
            n = i + 1
        ));
    }
    cyc_src.push_str("  def self.m14(flag)\n    m0(false) if flag\n    SEED\n  end\n  VALUE = m0(false) || SEED\nend\n");

    let run = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/pass2_params_controller.rb",
            r#"class Pass2ParamsController < ApplicationController
  def index
    render plain: "ok"
  end

  def check_fetch
    render plain: params.fetch((identity "k"), "fallback").to_s
  end

  def check_unsafe
    val = params[:item]
    h = val.to_unsafe_h
    render plain: h[:a].to_s
  end

  private

  def identity(s)
    s
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/p2\", to: \"pass2_params#index\"\n  get \"/p2_fetch\", to: \"pass2_params#check_fetch\"\n  get \"/p2_unsafe\", to: \"pass2_params#check_unsafe\"\nend\n",
        )
        // [32] Method redefinition order across openings
        .write("app/services/a_mdef_owner.rb", "class MdefOwner\n  def self.mode = 1\nend\n")
        .write("app/services/mdef_owner.rb", "class MdefOwner\n  def self.mode = 2\nend\n")
        // [33] Include hook running at load time
        .write("app/services/a_inc_owner.rb", "class IncOwner\n  SEED = 3\nend\n")
        .write(
            "app/services/inc_owner.rb",
            "class IncOwner\n  module Hook\n    def self.included(base)\n      @seen = SEED\n    end\n    def self.seen = @seen\n  end\n  include Hook\nend\n",
        )
        // [34] Nested opening constant read
        .write("app/services/a_cfg_owner.rb", "class CfgOwner\n  module Config\n    SEED = 3\n  end\nend\n")
        .write("app/services/cfg_owner.rb", "class CfgOwner\n  module Config\n    VALUE = SEED\n  end\nend\n")
        // [36] Reconsider canonical opening immediately once prerequisite is placed
        .write("app/services/a_prio_owner.rb", "class PrioOwner\n  SEED = 1\nend\n")
        .write("app/services/prio_owner.rb", "class PrioOwner\n  USED = SEED\n  def self.ready = true\nend\n")
        .write("app/services/zz_prio_owner.rb", "class PrioOwner\n  READY_AT_LOAD = respond_to?(:ready)\nend\n")
        // [37] Absolute const_defined?("::Integer") does not suppress lexical AbsOwner::Integer
        .write("app/services/a_abs_owner.rb", "class AbsOwner\n  Integer = 7\nend\n")
        .write("app/services/abs_owner.rb", "class AbsOwner\n  VALUE = AbsOwner.const_defined?(\"::Integer\") ? Integer : nil\nend\n")
        // [38] App-defined self.tap without yielded arg runs default reading SEED
        .write("app/services/a_tap_owner.rb", "class TapOwner\n  SEED = 3\nend\n")
        .write("app/services/tap_owner.rb", "class TapOwner\n  def self.tap\n    yield\n  end\n  VALUE = tap { |x = SEED| x }\nend\n")
        // [39] Cyclic branching call graph bounded
        .write("app/services/a_cyc_owner.rb", "class CycOwner\n  SEED = 5\nend\n")
        .write("app/services/cyc_owner.rb", &cyc_src)
        // [40] Two synthetic-span proc defaults do not alias each other
        .write("app/services/a_proc_owner.rb", "class ProcOwner\n  SEED = 3\nend\n")
        .write("app/services/proc_owner.rb", "class ProcOwner\n  VALUE = proc { |x = 0| x }.call + proc { |x = SEED| x }.call\nend\n")
        .run_ruby(
            r#"
require_relative "app/controllers/pass2_params_controller"

# [31] Parenthesized scalar-typed key expression in fetch
c1 = Pass2ParamsController.new
c1.params = { "k" => "found" }
c1.check_fetch
raise "fetch grouping broken: #{c1.response_body.inspect}" unless c1.response_body == "found"

# [41] ParamValue.to_unsafe_h keeps Hash indifferent and raises NoMethodError on Array
c2 = Pass2ParamsController.new
c2.params = { "item" => { "a" => "ok" } }
c2.check_unsafe
raise "hash to_unsafe_h broken: #{c2.response_body.inspect}" unless c2.response_body == "ok"

arr_raised = false
begin
  c3 = Pass2ParamsController.new
  c3.params = { "item" => ["a", "b"] }
  c3.check_unsafe
rescue NoMethodError
  arr_raised = true
end
raise "array to_unsafe_h should raise NoMethodError" unless arr_raised

# [32]-[40] Opening order regressions
raise "mdef order broken: #{MdefOwner.mode.inspect}" unless MdefOwner.mode == 2
raise "include hook dep broken: #{IncOwner::Hook.seen.inspect}" unless IncOwner::Hook.seen == 3
raise "nested config const broken: #{CfgOwner::Config::VALUE.inspect}" unless CfgOwner::Config::VALUE == 3
raise "canonical priority broken: #{PrioOwner::READY_AT_LOAD.inspect}" unless PrioOwner::READY_AT_LOAD == true
raise "abs const_defined? broken: #{AbsOwner::VALUE.inspect}" unless AbsOwner::VALUE == 7
raise "app-defined tap broken: #{TapOwner::VALUE.inspect}" unless TapOwner::VALUE == 3
raise "cyclic call graph broken: #{CycOwner::VALUE.inspect}" unless CycOwner::VALUE == 5
raise "distinct proc defaults broken: #{ProcOwner::VALUE.inspect}" unless ProcOwner::VALUE == 3

puts "ALL_2645_PASS2_OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ALL_2645_PASS2_OK\n", "stderr:\n{}", run.stderr);

    // [35] Load-time `const_set(:SEED, 3)` provider must precede `VALUE = SEED` reader
    // (tested directly via `emit_library` since static analysis flags dynamic-only constants).
    let mut cs_tree = std::collections::HashMap::new();
    cs_tree.insert(
        std::path::PathBuf::from("app/services/a_cs_owner.rb"),
        b"class CsOwner\n  DECLARED = const_set(:SEED, 3)\nend\n".to_vec(),
    );
    cs_tree.insert(
        std::path::PathBuf::from("app/services/cs_owner.rb"),
        b"class CsOwner\n  VALUE = SEED\nend\n".to_vec(),
    );
    let cs_app = roundhouse::ingest::ingest_app_from_tree(cs_tree).expect("ingest cs_owner");
    let cs_files = roundhouse::emit::ruby::emit_library(&cs_app);
    let cs_rb = cs_files
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("cs_owner.rb"))
        .map(|f| f.content.as_str())
        .expect("cs_owner.rb emitted");
    let decl_pos = cs_rb.find("const_set").expect("const_set emitted");
    let val_pos = cs_rb.find("VALUE = SEED").expect("VALUE = SEED emitted");
    assert!(
        decl_pos < val_pos,
        "const_set provider must be emitted ahead of VALUE = SEED reader:\n{cs_rb}"
    );
    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(format!("{cs_rb}\nraise unless CsOwner::VALUE == 3"))
        .output()
        .expect("run ruby on cs_owner");
    assert!(
        out.status.success(),
        "cs_owner ruby check failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn coderabbit_pass3_openings_and_params_regressions() {
    let run = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/services/pass3_splat_service.rb",
            r#"class Pass3SplatService
  #: (Roundhouse::ParamValue, Array[untyped]) -> untyped
  def self.splat_read(item, keys)
    item[*keys]
  end

  #: (Roundhouse::ParamValue, Array[untyped], untyped) -> untyped
  def self.splat_write(item, keys, val)
    item[*keys] = val
    item[*keys]
  end

  #: (Roundhouse::ParamValue?, Array[untyped], untyped) -> untyped
  def self.splat_or_assign(raw, keys, val)
    raw[*keys] ||= val
  end

  def self.params_splat_roundtrip
    p = ActionController::Parameters.new({ "id" => "ok", "slot" => nil })
    k = [:id]
    before_read = p[*k]
    p[*k] = "updated"
    after_write = p[*k]
    slot_keys = [:slot]
    or_val = p[*slot_keys] ||= "filled"
    [before_read, after_write, or_val, p["slot"]]
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\nend\n",
        )
        // [3] Conditional definition predicate referencing constant from earlier opening
        .write("app/services/a_cond_owner.rb", "class CondOwner\n  FEATURE = true\nend\n")
        .write(
            "app/services/cond_owner.rb",
            "class CondOwner\n  if FEATURE\n    def self.mode = :on\n  end\nend\n",
        )
        // [4] Inherited const_defined?(:SEED) must not suppress lexical Owner::SEED read
        .write("app/services/a_inh_owner.rb", "class InhOwner\n  SEED = :lexical\nend\n")
        .write(
            "app/services/inh_owner.rb",
            "class InhOwner\n  class Base\n    SEED = :inherited\n  end\n  class Child < Base\n    VALUE = const_defined?(:SEED) ? SEED : nil\n  end\nend\n",
        )
        // [5] Unresolved self.merge({key: 1}) returning {} must not skip optional default
        .write("app/services/a_merge_owner.rb", "class MergeOwner\n  SEED = 42\nend\n")
        .write(
            "app/services/merge_owner.rb",
            "class MergeOwner\n  def self.merge(_)\n    {}\n  end\n  def self.build(x = SEED)\n    x\n  end\n  VALUE = build(**self.merge({ key: 1 }))\nend\n",
        )
        // [6] Cross-unit method call whose body reads constant defined in another unit
        .write("app/services/a_xcall_owner.rb", "class XcallOwner\n  def self.ready = SEED\nend\n")
        .write("app/services/b_xcall_owner.rb", "class XcallOwner\n  SEED = 3\nend\n")
        .write("app/services/xcall_owner.rb", "class XcallOwner\n  VALUE = ready\nend\n")
        // [7] Native class-variable @@seed initialized before reader opening
        .write("app/services/a_cvar_owner.rb", "class CvarOwner\n  @@seed = nil\nend\n")
        .write("app/services/cvar_owner.rb", "class CvarOwner\n  VALUE = @@seed\nend\n")
        // [8] Proc array unpacking for empty array on === / call / [], plus Proc.new.yield
        .write("app/services/a_unpack_owner.rb", "class UnpackOwner\n  SEED = 3\nend\n")
        .write(
            "app/services/unpack_owner.rb",
            "class UnpackOwner\n  FROM_CASE = (proc { |x = SEED, y = 2| x }).===([])\n  FROM_YIELD = Proc.new { |x = SEED, y = 2| x }.yield([])\n  FROM_LAMBDA = (lambda { |x = 99, y = 2| x }).call([])\nend\n",
        )
        // [9] Namespaced multi-opening constant reads (::Ns::Owner::SEED, Ns::Owner::SEED, Owner::SEED)
        .write("app/services/ns/a_owner.rb", "module Ns\n  class Owner\n    SEED = 3\n  end\nend\n")
        .write(
            "app/services/ns/owner.rb",
            "module Ns\n  class Owner\n    VALUE_ROOTED = ::Ns::Owner::SEED\n    VALUE_REL = Ns::Owner::SEED\n    VALUE_SHORT = Owner::SEED\n  end\nend\n",
        )
        // [10] Inherited class method and initialize walking superclass chain across openings
        .write("app/services/a_inh_method_owner.rb", "class InhMethodOwner\n  SEED = 3\nend\n")
        .write(
            "app/services/inh_method_owner.rb",
            "class InhMethodOwner\n  class Base\n    def self.read\n      SEED\n    end\n    def initialize\n      @v = SEED\n    end\n    def v = @v\n  end\n  class Child < Base\n  end\n  class GrandChild < Child\n  end\n  VALUE = Child.read\n  GRAND_VALUE = GrandChild.read\n  INST_VALUE = Child.new.v\nend\n",
        )
        // [11] Cross-unit inherited class method reading sibling-unit constant
        .write(
            "app/services/a_xinh_owner.rb",
            "class XinhOwner\n  class Base\n    def self.read\n      SEED\n    end\n  end\nend\n",
        )
        .write("app/services/b_xinh_owner.rb", "class XinhOwner\n  SEED = 7\nend\n")
        .write(
            "app/services/xinh_owner.rb",
            "class XinhOwner\n  class Child < Base\n  end\n  VALUE = Child.read\nend\n",
        )
        .run_ruby(
            r#"
# [1] & [2] Splat read, write, and compound assign on ParamValue / ParamValue? / Parameters
bag = { "id" => "ok", "slot" => nil }
raise "ParamValue splat_read hash broken" unless Pass3SplatService.splat_read(bag, [:id]) == "ok"
raise "ParamValue splat_read string broken" unless Pass3SplatService.splat_read("abc", [0, 1]) == "a"
raise "ParamValue splat_write hash broken" unless Pass3SplatService.splat_write(bag, [:id], "new") == "new" && bag["id"] == "new"
str_buf = +"abc"
raise "ParamValue splat_write string broken" unless Pass3SplatService.splat_write(str_buf, [0, 1], "Z") == "Z" && str_buf == "Zbc"
raise "ParamValue? splat ||= string broken" unless Pass3SplatService.splat_or_assign(+"abc", [0, 1], "x") == "a"
raise "ParamValue? splat ||= hash broken" unless Pass3SplatService.splat_or_assign(bag, [:slot], "filled") == "filled" && bag["slot"] == "filled"
raise "Parameters splat roundtrip broken" unless Pass3SplatService.params_splat_roundtrip == ["ok", "updated", "filled", "filled"]

raise "cond def broken: #{CondOwner.mode.inspect}" unless CondOwner.mode == :on
raise "const_defined? inherited vs lexical broken: #{InhOwner::Child::VALUE.inspect}" unless InhOwner::Child::VALUE == :lexical
raise "unresolved merge default broken: #{MergeOwner::VALUE.inspect}" unless MergeOwner::VALUE == 42
raise "cross-unit method call broken: #{XcallOwner::VALUE.inspect}" unless XcallOwner::VALUE == 3
raise "cvar initializer order broken: #{CvarOwner::VALUE.inspect}" unless CvarOwner::VALUE.nil?
raise "proc unpack === broken: #{UnpackOwner::FROM_CASE.inspect}" unless UnpackOwner::FROM_CASE == 3
raise "proc unpack yield broken: #{UnpackOwner::FROM_YIELD.inspect}" unless UnpackOwner::FROM_YIELD == 3
raise "lambda strict array arg broken: #{UnpackOwner::FROM_LAMBDA.inspect}" unless UnpackOwner::FROM_LAMBDA == []
raise "ns rooted const read broken: #{Ns::Owner::VALUE_ROOTED.inspect}" unless Ns::Owner::VALUE_ROOTED == 3
raise "ns rel const read broken: #{Ns::Owner::VALUE_REL.inspect}" unless Ns::Owner::VALUE_REL == 3
raise "ns short const read broken: #{Ns::Owner::VALUE_SHORT.inspect}" unless Ns::Owner::VALUE_SHORT == 3
raise "inherited class method broken: #{InhMethodOwner::VALUE.inspect}" unless InhMethodOwner::VALUE == 3
raise "grandchild inherited class method broken: #{InhMethodOwner::GRAND_VALUE.inspect}" unless InhMethodOwner::GRAND_VALUE == 3
raise "inherited initialize broken: #{InhMethodOwner::INST_VALUE.inspect}" unless InhMethodOwner::INST_VALUE == 3
raise "cross-unit inherited class method broken: #{XinhOwner::VALUE.inspect}" unless XinhOwner::VALUE == 7

puts "ALL_2645_PASS3_OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ALL_2645_PASS3_OK\n", "stderr:\n{}", run.stderr);
}
