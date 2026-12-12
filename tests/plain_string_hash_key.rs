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
