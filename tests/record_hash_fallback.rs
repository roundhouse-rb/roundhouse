//! `Ty::Record` (such as `params.expect(agent: [:name, { access_entries: [] }])`)
//! falls back through `hash_method` for Hash/Parameters methods like `to_h`,
//! `merge`, `key?`, `fetch`, and `symbolize_keys`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app_from_tree;

const SCHEMA: &str = r#"
ActiveRecord::Schema.define do
  create_table :agents do |t|
    t.string :name
    t.string :token
  end
end
"#;

const CONTROLLER: &str = r##"
class AgentsController < ActionController::Base
  def create
    attrs = params.expect(agent: [:name, :token, { access_entries: [] }])
    merged = attrs.merge(created_by: "a@b.c")
    plain = attrs.to_h
    plain.delete("token") if plain["token"].blank?
    has_name = attrs.key?(:name)
    sym = plain.symbolize_keys
    transformed = attrs.to_h { [1, 2] }.fetch(1) + 1
    left = params.expect(agent: [{ access_entries: [] }])
    right = params.expect(agent: [:name, { access_entries: [] }])
    upper_name = left.merge(right).fetch(:name).upcase
    render plain: "#{has_name}|#{merged["created_by"]}|#{sym[:name]}|#{sym.key?(:token)}|#{transformed}|#{upper_name}"
  end
end
"##;

const RECORD_HELPER: &str = r#"
class RecordOps
  #: ({ name: String, access_entries: Array[String] }) -> Integer
  def self.transformed_value(record)
    record.to_h { [1, 2] }.fetch(1) + 1
  end

  #: ({ access_entries: Array[String] }, { name: String, access_entries: Array[String] }) -> String
  def self.merged_name(left, right)
    left.merge(right).fetch(:name).upcase
  end
end
"#;

const RUNTIME_CONTROLLER: &str = r##"
class AgentsController < ActionController::Base
  skip_before_action :verify_authenticity_token

  def create
    merged = params.expect(agent: [:name, :token, { access_entries: [] }]).merge(created_by: "a@b.c")
    attrs = params.expect(agent: [:name, :token, { access_entries: [] }])
    plain = attrs.to_h
    plain.delete("token") if plain["token"].blank?
    has_name = attrs.key?(:name)
    sym = plain.symbolize_keys
    transformed = RecordOps.transformed_value({ name: "alpha", access_entries: ["read"] })
    upper_name = RecordOps.merged_name({ access_entries: ["read"] }, { name: "alpha", access_entries: ["read"] })
    render plain: "#{has_name}|#{merged[:created_by]}|#{sym[:name]}|#{sym.key?(:token)}|#{sym[:access_entries].length}|#{transformed}|#{upper_name}"
  end
end
"##;

#[test]
fn params_expect_record_supports_hash_methods() {
    let model = "class Agent < ApplicationRecord\nend\n";
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", SCHEMA),
        ("app/models/agent.rb", model),
        ("app/controllers/agents_controller.rb", CONTROLLER),
        ("app/lib/record_ops.rb", RECORD_HELPER),
    ]
    .into_iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);
    let errors: Vec<_> = diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(
        errors.is_empty(),
        "Ty::Record from params.expect must support to_h (plain & block), merge (Hash & Record), key?, symbolize_keys via hash_method fallback: {errors:?}"
    );
}

#[test]
fn params_expect_record_hash_methods_emit_and_run() {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n")
        .write("app/models/agent.rb", "class Agent < ApplicationRecord\nend\n")
        .write("app/lib/record_ops.rb", RECORD_HELPER)
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("app/controllers/agents_controller.rb", RUNTIME_CONTROLLER)
        .write("config/routes.rb", "Rails.application.routes.draw do\n  post \"/agents\", to: \"agents#create\"\nend\n")
        .run_ruby(
            r#"
require "stringio"
body = "agent[name]=alpha&agent[token]=&agent[access_entries][]=read"
status, _headers, chunks = Main.run_rack(
  "REQUEST_METHOD" => "POST",
  "PATH_INFO" => "/agents",
  "QUERY_STRING" => "",
  "CONTENT_TYPE" => "application/x-www-form-urlencoded",
  "CONTENT_LENGTH" => body.bytesize.to_s,
  "rack.input" => StringIO.new(body),
)
text = chunks.join.strip
raise "unexpected response: status=#{status} body=#{text.inspect}" unless status == 200 && text == "true|a@b.c|alpha|false|1|3|ALPHA"
puts "PASS"
"#,
        )
        .assert_passes();
}
