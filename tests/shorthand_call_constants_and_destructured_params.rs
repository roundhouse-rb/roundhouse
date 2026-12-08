//! Tests for:
//! 1. Resolving constant references inside shorthand `.()` / `&.(...)` calls
//!    (workaround for Rubydex v0.4.2 returning early when `message_loc()` is None).
//! 2. Desugaring destructured positional method parameters (`def f((a, b, c))`)
//!    across controllers, models, and library classes.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;

fn app_from_files(files: &[(&str, &str)]) -> roundhouse::App {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn error_messages(app: &roundhouse::App) -> Vec<String> {
    let mut msgs: Vec<String> = app
        .routes
        .diagnostics
        .iter()
        .chain(diagnose(app).iter())
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message.clone())
        .collect();
    msgs.sort();
    msgs
}

#[test]
fn constants_inside_shorthand_dot_paren_calls_resolve_cleanly() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/jwt", to: "tokens#show"
end
"##,
        ),
        (
            "app/services/signer.rb",
            r##"
module Signer
  class BadKey < StandardError; end
  ALG = "RS256"

  def self.build_token(key_pem)
    encode = ->(part) { Base64.urlsafe_encode64(part, padding: false) }
    header = encode.(JSON.generate(alg: ALG, typ: "JWT"))
    digest = encode.(OpenSSL::Digest.new("SHA256").hexdigest(header))
    raise BadKey, "bad" if digest.empty?
    "#{header}.#{digest}"
  end
end
"##,
        ),
        (
            "app/controllers/tokens_controller.rb",
            r##"
class TokensController < ApplicationController
  def show
    render plain: Signer.build_token("pem")
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected JSON, OpenSSL::Digest, and lexical constants inside fn.(...) to resolve"
    );
}

#[test]
fn destructured_positional_params_work_across_controller_model_and_service() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "items" do |t|
    t.string "name", null: false
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/items", to: "items#index"
end
"##,
        ),
        (
            "app/models/item.rb",
            r##"
class Item < ApplicationRecord
  def format_pair((left, right))
    "#{left}:#{right}"
  end
end
"##,
        ),
        (
            "app/services/formatter.rb",
            r##"
class Formatter
  def self.combine((a, b), suffix)
    "#{a}-#{b}-#{suffix}"
  end
end
"##,
        ),
        (
            "app/controllers/items_controller.rb",
            r##"
class ItemsController < ApplicationController
  def index
    render_failure([401, "invalid_key", "Unknown key"])
  end

  private

  def render_failure((status, code, message))
    render json: { error: { code: code, detail: message } }, status: status
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected destructured positional params to ingest and analyze cleanly"
    );
    let ctrl = app
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "ItemsController")
        .expect("ItemsController");
    let helper = ctrl
        .actions()
        .find(|a| a.name.as_str() == "render_failure")
        .expect("render_failure helper");
    assert_eq!(helper.params.fields.len(), 1);
}
