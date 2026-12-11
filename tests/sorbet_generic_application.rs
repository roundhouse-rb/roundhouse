use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::ingest::ingest_app_from_tree;

fn ingest(files: &[(&str, &str)]) -> roundhouse::App {
    let mut tree: HashMap<PathBuf, Vec<u8>> = [
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"gauges\", force: :cascade do |t|\n    t.string \"label\", null: false\n  end\nend\n",
        ),
        ("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\nend\n"),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/gauges\", to: \"gauges#index\"\nend\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();
    for (p, c) in files {
        tree.insert(PathBuf::from(p), c.as_bytes().to_vec());
    }
    ingest_app_from_tree(tree).expect("ingest")
}

fn generic_flag(app: &roundhouse::App, name: &str) -> bool {
    app.library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == name)
        .unwrap_or_else(|| panic!("{name} is a library class"))
        .is_sorbet_generic
}

#[test]
fn extend_t_generic_marks_the_class() {
    let app = ingest(&[
        ("app/services/box.rb", "class Box\n  extend T::Generic\n  Elem = type_member\nend\n"),
        ("app/services/plain.rb", "class Plain\nend\n"),
    ]);
    assert!(generic_flag(&app, "Box"));
    assert!(!generic_flag(&app, "Plain"));
}

#[test]
fn only_t_generic_marks_the_class_and_a_leading_colon_is_fine() {
    let app = ingest(&[
        ("app/services/rooted.rb", "class Rooted\n  extend ::T::Generic\n  Elem = type_member\nend\n"),
        ("app/services/typed.rb", "class Typed\n  extend T::Sig\n  extend T::Helpers\nend\n"),
    ]);
    assert!(generic_flag(&app, "Rooted"));
    assert!(!generic_flag(&app, "Typed"));
}
