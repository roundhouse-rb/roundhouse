//! `count(column)` answers an Integer, as a bare `count` does: a class method ending in one returns an Integer, not
//! the Array of records `first(n)` / `last(n)` answer.

use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};

#[test]
fn a_class_method_ending_in_a_column_count_returns_an_integer() {
    let tree: std::collections::HashMap<std::path::PathBuf, Vec<u8>> = [
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/models/thing.rb",
            "class Thing < ApplicationRecord\n  def self.named\n    where(name: \"x\").count(:name)\n  end\n\n  def self.probe\n    named.foo\n  end\nend\n",
        ),
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define(version: 1) do\n  create_table \"things\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n",
        ),
    ]
    .iter()
    .map(|(p, c)| (std::path::PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    let found: Vec<String> = diagnose(&app)
        .into_iter()
        .filter(|d| matches!(d.kind, DiagnosticKind::SendDispatchFailed { .. }))
        .map(|d| format!("{:?}", d.kind))
        .collect();
    assert_eq!(found, [r#"SendDispatchFailed { method: Symbol("foo"), recv_ty: Int }"#]);
}
