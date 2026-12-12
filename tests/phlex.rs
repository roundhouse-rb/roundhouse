//! Phlex components (`ingest::phlex`). No lowering is supported yet, so
//! a component is refused at its class, never passed through with a
//! superclass the emitted tree does not define, and the gem is never
//! compiled from its source.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::gems::{fate_of, GemFate};
use roundhouse::ingest::{ingest_app_from_tree, survey, IngestError};

const SCHEMA: &str = "ActiveRecord::Schema.define(version: 1) do\n  \
    create_table :articles do |t|\n    t.string :title\n  end\nend\n";

fn tree(files: &[(&str, &str)]) -> HashMap<PathBuf, Vec<u8>> {
    let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    tree.insert(PathBuf::from("db/schema.rb"), SCHEMA.as_bytes().to_vec());
    tree.insert(PathBuf::from("app/models/article.rb"), b"class Article < ApplicationRecord\nend\n".to_vec());
    tree.insert(
        PathBuf::from("config/routes.rb"),
        b"Rails.application.routes.draw do\n  resources :articles, only: :index\nend\n".to_vec(),
    );
    for (path, text) in files {
        tree.insert(PathBuf::from(path), text.as_bytes().to_vec());
    }
    tree
}

const CARD: &str = "class Card < Phlex::HTML\n  def initialize(title:)\n    @title = title\n  end\n\n  def view_template\n    h2 { @title }\n  end\nend\n";

const BASE: &str = "class ApplicationComponent < Phlex::HTML\nend\n";

const BADGE: &str = "class Badge < ApplicationComponent\n  def view_template\n    span(class: \"badge\") { \"new\" }\n  end\nend\n";

fn unsupported(gaps: &[IngestError]) -> Vec<String> {
    gaps.iter()
        .filter_map(|g| match g {
            IngestError::Unsupported { file, message } => Some(format!("{file}: {message}")),
            _ => None,
        })
        .collect()
}

/// Strict ingest stops at the component, at its superclass.
#[test]
fn a_component_is_refused() {
    let err = ingest_app_from_tree(tree(&[("app/components/card.rb", CARD)])).expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("app/components/card.rb"), "{text}");
    assert!(text.contains("1:14: Phlex component: `Card` renders through `Phlex::HTML`"), "{text}");
}

/// A component reaches Phlex through the app's own base class too, and
/// survey mode records every one and keeps going.
#[test]
fn survey_records_each_component_through_an_app_base_class() {
    survey::activate();
    let result = ingest_app_from_tree(tree(&[
        ("app/components/application_component.rb", BASE),
        ("app/components/badge.rb", BADGE),
        ("app/components/card.rb", CARD),
    ]));
    let gaps = unsupported(&survey::drain());
    result.expect("survey ingest recovers");
    for (file, name, parent) in [
        ("application_component.rb", "ApplicationComponent", "Phlex::HTML"),
        ("badge.rb", "Badge", "ApplicationComponent"),
        ("card.rb", "Card", "Phlex::HTML"),
    ] {
        let wanted = format!("Phlex component: `{name}` renders through `{parent}`");
        assert!(gaps.iter().any(|g| g.contains(file) && g.contains(&wanted)), "{wanted} in {gaps:#?}");
    }
    assert_eq!(gaps.len(), 3, "{gaps:#?}");
}

/// A reopening in another file, read first, names no superclass: the
/// refusal is still at the opening that renders through Phlex.
#[test]
fn a_reopened_component_is_refused_at_its_superclass() {
    let reopening = "class Card\n  def extra\n    \"x\"\n  end\nend\n";
    let err = ingest_app_from_tree(tree(&[("app/components/a_card_ext.rb", reopening), ("app/components/card.rb", CARD)]))
        .expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("app/components/card.rb"), "{text}");
    assert!(text.contains("1:14: Phlex component: `Card` renders through `Phlex::HTML`"), "{text}");
}

/// A component declared in a test file is refused too: test-file classes
/// join the library classes only later, for analysis.
#[test]
fn a_component_in_a_test_file_is_refused() {
    let test = format!("{CARD}\nclass CardTest < ActiveSupport::TestCase\n  test \"renders\" do\n    assert true\n  end\nend\n");
    let err = ingest_app_from_tree(tree(&[("test/components/card_test.rb", &test)])).expect_err("refused");
    let text = err.to_string();
    assert!(text.contains("test/components/card_test.rb"), "{text}");
    assert!(text.contains("Phlex component: `Card` renders through `Phlex::HTML`"), "{text}");
}

/// A test file's classes keep their superclass as written (`Base`, not
/// `Views::Base`), so it is looked up from the class's namespace: survey
/// mode records the component through the base class as well.
#[test]
fn survey_records_a_test_file_component_through_a_relative_base_class() {
    let test = "module Views\n  class Base < Phlex::HTML\n  end\n\n  class Card < Base\n    def view_template\n      h2 { \"x\" }\n    end\n  end\nend\n\nclass CardTest < ActiveSupport::TestCase\n  test \"renders\" do\n    assert true\n  end\nend\n";
    survey::activate();
    let result = ingest_app_from_tree(tree(&[("test/components/card_test.rb", test)]));
    let gaps = unsupported(&survey::drain());
    result.expect("survey ingest recovers");
    for (name, parent) in [("Views::Base", "Phlex::HTML"), ("Views::Card", "Base")] {
        let wanted = format!("Phlex component: `{name}` renders through `{parent}`");
        assert!(gaps.iter().any(|g| g.contains("card_test.rb") && g.contains(&wanted)), "{wanted} in {gaps:#?}");
    }
    assert_eq!(gaps.len(), 2, "{gaps:#?}");
}

/// A library class's parent is already resolved, so an unrelated class of the same name in its namespace is not taken.
#[test]
fn survey_keeps_a_library_components_resolved_parent() {
    let base = "module A\n  class B < Phlex::HTML\n  end\nend\n";
    let unrelated = "module Ns\n  module A\n    class B\n    end\n  end\nend\n";
    let card = "module Ns\n  class Card < ::A::B\n    def view_template\n      h2 { \"x\" }\n    end\n  end\nend\n";
    survey::activate();
    let result = ingest_app_from_tree(tree(&[
        ("app/components/a/b.rb", base),
        ("app/models/ns/a/b.rb", unrelated),
        ("app/components/ns/card.rb", card),
    ]));
    let gaps = unsupported(&survey::drain());
    result.expect("survey ingest recovers");
    assert!(gaps.iter().any(|g| g.contains("Phlex component: `Ns::Card`")), "{gaps:#?}");
    assert!(!gaps.iter().any(|g| g.contains("`Ns::A::B`")), "{gaps:#?}");
}

/// A class that does not render through Phlex is left alone.
#[test]
fn an_unrelated_class_is_not_a_component() {
    let presenter = "class ArticlePresenter\n  def html\n    \"<p>x</p>\"\n  end\nend\n";
    ingest_app_from_tree(tree(&[("app/presenters/article_presenter.rb", presenter)])).expect("ingest");
}

/// Modeled, so `ingest::auto_source_gems` never compiles them from source:
/// that is what used to bring in refract's run-time compiler.
#[test]
fn phlex_and_phlex_rails_are_modeled() {
    assert_eq!(fate_of("phlex"), GemFate::Modeled);
    assert_eq!(fate_of("phlex-rails"), GemFate::Modeled);
}
