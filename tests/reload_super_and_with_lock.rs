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
