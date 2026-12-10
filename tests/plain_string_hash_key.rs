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
