//! `local_assigns.fetch(:k, default)` and `local_assigns.key?(:k)` must
//! distinguish an explicit `k: nil` passed by the caller from an omitted
//! local (matching Rails' Hash semantics rather than falling back on `nil?`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use roundhouse::ingest::ingest_app_from_tree;
use roundhouse::project::{BuildTarget, target_files};

#[test]
fn partial_local_assigns_fetch_and_key_preserve_explicit_nil_across_targets() {
    let tree: HashMap<PathBuf, Vec<u8>> = [
        (
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        ),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        (
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"cards\", force: :cascade do |t|\n    t.string \"title\", null: false\n  end\nend\n",
        ),
        ("app/models/card.rb", "class Card < ApplicationRecord\nend\n"),
        (
            "app/controllers/cards_controller.rb",
            "class CardsController < ApplicationController\n  def show\n    @card = Card.first\n  end\nend\n",
        ),
        (
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :cards, only: %i[show]\nend\n",
        ),
        (
            "app/views/layouts/application.html.erb",
            "<html><body><%= yield %></body></html>\n",
        ),
        (
            "app/views/cards/_panel.html.erb",
            "<% action = local_assigns.fetch(:action, \"advance\") %><% present = local_assigns.key?(:action) %><div data-action=\"<%= action %>\" data-present=\"<%= present %>\"><%= card.title %></div>\n",
        ),
        (
            "app/views/cards/show.html.erb",
            "<%= render \"cards/panel\", card: @card %>\n<%= render \"cards/panel\", card: @card, action: nil %>\n",
        ),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
    .collect();

    let mut app = ingest_app_from_tree(tree).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let files = target_files(&app, Path::new("."), target).expect("emit");
        let partial = &files
            .iter()
            .find(|(p, _)| p == "app/views/cards/_panel.rb")
            .expect("_panel.rb")
            .1;
        let show = &files
            .iter()
            .find(|(p, _)| p == "app/views/cards/show.rb")
            .expect("show.rb")
            .1;
        assert!(
            partial.contains("__rh_la_has_action"),
            "{target:?}: partial must track explicit presence of :action:\n{partial}"
        );
        assert!(
            show.contains("true"),
            "{target:?}: caller passing `action: nil` must pass presence=true:\n{show}"
        );
        for (path, src) in [("app/views/cards/_panel.rb", partial), ("app/views/cards/show.rb", show)] {
            let parsed = ruby_prism::parse(src.as_bytes());
            let errs: Vec<_> = parsed.errors().map(|e| String::from_utf8_lossy(e.message()).into_owned()).collect();
            assert!(errs.is_empty(), "{target:?} {path} syntax errors: {errs:?}\n{src}");
        }
    }
}
