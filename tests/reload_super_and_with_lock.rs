//! `super` inside a model's `reload`/`lock!` override preserves the subclass
//! type (not `ActiveRecord::Base`), and `record.with_lock { ... }` adopts the
//! block's return type (mirroring `transaction`).

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::ingest::ingest_app_from_tree;

fn check_errors(files: &[(&str, &str)]) -> Vec<String> {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);
    diagnose(&app)
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect()
}

#[test]
fn model_reload_override_calling_super_preserves_self_type() {
    let schema = r#"
ActiveRecord::Schema.define do
  create_table :cards do |t|
    t.string :title
    t.integer :column_id
  end
end
"#;
    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";
    let concern = r#"
module Trackable
  extend ActiveSupport::Concern

  def tracked_tag
    "tracked"
  end
end
"#;
    let card = r#"
class Card < ApplicationRecord
  include Trackable

  def reload(*)
    @memo = nil
    super
  end

  def lock!(*)
    @memo = nil
    super
  end

  def label
    title.to_s
  end
end
"#;
    let service = r##"
class CardChecker
  def check(card_id)
    card = Card.find(card_id)
    reloaded = card.reload
    reloaded.update!(title: "ok")
    col = reloaded.column_id
    lbl = card.lock!.label
    "#{col}:#{lbl}:#{reloaded.tracked_tag}"
  end
end
"##;
    let errors = check_errors(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", app_record),
        ("app/models/concerns/trackable.rb", concern),
        ("app/models/card.rb", card),
        ("app/models/card_checker.rb", service),
    ]);
    assert!(
        errors.is_empty(),
        "reload/lock! override calling super must keep Card type instead of ActiveRecord::Base: {errors:?}"
    );
}

#[test]
fn model_with_lock_returns_block_value_type() {
    let schema = r#"
ActiveRecord::Schema.define do
  create_table :experiments do |t|
    t.string :name
  end
  create_table :experiment_runs do |t|
    t.integer :experiment_id
    t.integer :round
  end
end
"#;
    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n";
    let experiment = r#"
class Experiment < ApplicationRecord
  has_many :runs, class_name: "ExperimentRun"
end
"#;
    let run = r#"
class ExperimentRun < ApplicationRecord
  belongs_to :experiment

  def as_json(*)
    { id: id, round: round }
  end
end
"#;
    let service = r#"
class Runner
  def record(experiment_id)
    experiment = Experiment.find(experiment_id)
    run = experiment.with_lock do
      experiment.runs.create!(round: 1)
    end
    run.as_json
  end
end
"#;
    let errors = check_errors(&[
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", app_record),
        ("app/models/experiment.rb", experiment),
        ("app/models/experiment_run.rb", run),
        ("app/models/runner.rb", service),
    ]);
    assert!(
        errors.is_empty(),
        "experiment.with_lock returning ExperimentRun must preserve ExperimentRun type: {errors:?}"
    );
}

#[test]
fn with_lock_includes_escaping_break_value_types() {
    let schema = r#"
ActiveRecord::Schema.define do
  create_table :items do |t|
    t.string :name
  end
end
"#;
    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";
    let item = "class Item < ApplicationRecord\nend\n";
    let service = r#"
class Locker
  def maybe_break(item_id, stop)
    item = Item.find(item_id)
    item.with_lock do
      break 42 if stop
      "ok"
    end
  end

  def only_break(item_id)
    item = Item.find(item_id)
    item.with_lock do
      break 42
    end
  end

  def nested_break(item_id)
    item = Item.find(item_id)
    item.with_lock do
      [1, 2].each { break 99 }
      "ok"
    end
  end

  def rolled_back(item_id, stop)
    item = Item.find(item_id)
    item.with_lock do
      raise ::ActiveRecord::Rollback if stop
      "ok"
    end
  end

  def deferred_rollback(item_id)
    item = Item.find(item_id)
    item.with_lock do
      callback = -> { raise ActiveRecord::Rollback }
      "ok"
    end
  end
end
"#;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", app_record),
        ("app/models/item.rb", item),
        ("app/models/locker.rb", service),
    ]
    .into_iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);

    let cls = app.library_classes.iter().find(|c| c.name.0.as_str() == "Locker").unwrap();
    let maybe_ty = cls.methods.iter().find(|m| m.name.as_str() == "maybe_break").unwrap().body.ty.as_ref().unwrap();
    let only_ty = cls.methods.iter().find(|m| m.name.as_str() == "only_break").unwrap().body.ty.as_ref().unwrap();
    let nested_ty = cls.methods.iter().find(|m| m.name.as_str() == "nested_break").unwrap().body.ty.as_ref().unwrap();

    assert_eq!(
        maybe_ty,
        &roundhouse::ty::Ty::Union { variants: vec![roundhouse::ty::Ty::Int, roundhouse::ty::Ty::Str].into() },
        "escaping break value must be unioned into with_lock return type: {maybe_ty:?}"
    );
    assert_eq!(
        only_ty,
        &roundhouse::ty::Ty::Int,
        "break-only with_lock block must return break value type, not Bottom: {only_ty:?}"
    );
    assert_eq!(
        nested_ty,
        &roundhouse::ty::Ty::Str,
        "break inside nested iterator must not leak into with_lock return type: {nested_ty:?}"
    );
    // `transaction` swallows the Rollback and answers nil.
    let rolled_ty = cls.methods.iter().find(|m| m.name.as_str() == "rolled_back").unwrap().body.ty.as_ref().unwrap();
    assert_eq!(
        rolled_ty,
        &roundhouse::ty::Ty::Union { variants: vec![roundhouse::ty::Ty::Str, roundhouse::ty::Ty::Nil].into() },
        "a raised Rollback answers nil: {rolled_ty:?}"
    );
    let deferred_ty = cls.methods.iter().find(|m| m.name.as_str() == "deferred_rollback").unwrap().body.ty.as_ref().unwrap();
    assert_eq!(deferred_ty, &roundhouse::ty::Ty::Str, "a lambda that is only made raises nothing: {deferred_ty:?}");
}

#[test]
fn source_defined_parent_reload_nominal_return_is_not_rewritten_to_subclass() {
    let schema = r#"
ActiveRecord::Schema.define do
  create_table :parents do |t|
    t.string :type
    t.string :title
  end
end
"#;
    let app_record = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";
    let parent = r#"
class Parent < ApplicationRecord
  def reload(*)
    Parent.new
  end
end
"#;
    let card = r#"
class Card < Parent
  def child_only
    "only on card"
  end

  def reload(*)
    super.child_only
  end
end
"#;
    let tree: HashMap<PathBuf, Vec<u8>> = [
        ("db/schema.rb", schema),
        ("app/models/application_record.rb", app_record),
        ("app/models/parent.rb", parent),
        ("app/models/card.rb", card),
    ]
    .into_iter()
    .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
    .collect();
    let mut app = ingest_app_from_tree(tree).expect("ingest");
    let mut analyzer = Analyzer::for_source(&app);
    analyzer.analyze(&mut app);

    let reload_method = app
        .models
        .iter()
        .find(|m| m.name.0.as_str() == "Card")
        .and_then(|m| m.methods().find(|m| m.name.as_str() == "reload"))
        .or_else(|| {
            app.library_classes
                .iter()
                .find(|c| c.name.0.as_str() == "Card")
                .and_then(|c| c.methods.iter().find(|m| m.name.as_str() == "reload"))
        })
        .expect("Card#reload");
    let super_ty = match &*reload_method.body.node {
        roundhouse::expr::ExprNode::Send { recv: Some(recv), .. } => recv.ty.clone(),
        other => panic!("expected Send(super, child_only), got {other:?}"),
    };
    assert_eq!(
        super_ty,
        Some(roundhouse::ty::Ty::Class {
            id: roundhouse::ident::ClassId(roundhouse::ident::Symbol::from("Parent")),
            args: vec![].into(),
        }),
        "source-defined Parent#reload returning Parent.new must stay Parent on super, not rewrite to Card"
    );
    assert_ne!(
        reload_method.body.ty.as_ref(),
        Some(&roundhouse::ty::Ty::Str),
        "super.child_only must not resolve as Card#child_only -> Str when Parent#reload returns Parent"
    );
}
