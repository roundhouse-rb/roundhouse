//! `Ty::Record` (such as `params.expect(agent: [:name, { access_entries: [] }])`)
//! falls back through `hash_method` for Hash/Parameters methods like `to_h`,
//! `merge`, `key?`, `fetch`, and `symbolize_keys`.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app_from_tree;

#[test]
fn params_expect_record_supports_hash_methods() {
    let schema = r#"
ActiveRecord::Schema.define do
  create_table :agents do |t|
    t.string :name
    t.string :token
  end
end
"#;
    let model = "class Agent < ApplicationRecord\nend\n";
    let controller = r#"
class AgentsController < ActionController::Base
  def create
    attrs = params.expect(agent: [:name, :token, { access_entries: [] }])
    merged = attrs.merge(created_by: "a@b.c")
    plain = attrs.to_h
    plain.delete("token") if plain["token"].blank?
    has_name = attrs.key?(:name)
    sym = plain.symbolize_keys
    head(has_name && merged && sym ? :ok : :unprocessable_entity)
  end
end
"#;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", schema),
        ("app/models/agent.rb", model),
        ("app/controllers/agents_controller.rb", controller),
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
        "Ty::Record from params.expect must support to_h, merge, key?, symbolize_keys via hash_method fallback: {errors:?}"
    );
}
