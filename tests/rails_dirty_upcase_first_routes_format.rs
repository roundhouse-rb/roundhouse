//! Tests for:
//! 1. `ActiveModel::Dirty#restore_attributes` (both 0-arg and selective attribute
//!    list) in analysis and the Ruby/Spinel runtime.
//! 2. `String#upcase_first` and `String#downcase_first` in analysis, lowering,
//!    and `ActiveSupport` runtime wrappers.
//! 3. `format: false` on `scope`, `namespace`, and `resources` route blocks.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::build_target::BuildTarget;
use roundhouse::diagnostic::Severity;
use roundhouse::expr::{Expr, ExprNode};
use roundhouse::lower::routes::flatten_routes;
use roundhouse::lower::segment_pattern::NEVER;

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

fn has_call(expr: &Expr, const_name: &str, method_name: &str) -> bool {
    if let ExprNode::Send {
        recv: Some(r),
        method,
        ..
    } = &*expr.node
    {
        if method.as_str() == method_name {
            if let ExprNode::Const { path } = &*r.node {
                if path.last().map(|s| s.as_str()) == Some(const_name) {
                    return true;
                }
            }
        }
    }
    let mut found = false;
    expr.node.for_each_child(&mut |c| {
        if has_call(c, const_name, method_name) {
            found = true;
        }
    });
    found
}

#[test]
fn restore_attributes_upcase_first_and_scope_format_false_analyze_cleanly() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
    t.string "token"
    t.string "title"
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  scope "github/repos/:owner/:repo", format: false,
        constraints: { owner: /[A-Za-z0-9-]+/, repo: /[A-Za-z0-9._-]+/ } do
    get "commit", to: "sites#show"
    get "raw", to: "sites#raw", format: "json"
  end
  namespace :api, format: false do
    get "ping", to: "sites#show"
  end
  resources :sites, only: [:show], format: false
end
"##,
        ),
        (
            "app/models/site.rb",
            r##"
class Site < ApplicationRecord
  def reset_some
    restore_attributes([:token])
  end

  def reset_all
    restore_attributes
  end
end
"##,
        ),
        (
            "app/controllers/sites_controller.rb",
            r##"
class SitesController < ApplicationController
  def show
    site = Site.find_by(slug: params[:repo].to_s)
    if site
      site.restore_attributes([:token])
      site.restore_attributes
    end
    label = "token inválido".upcase_first
    lower = "Token".downcase_first
    render plain: "#{label} / #{lower}"
  end

  def raw
    render json: { ok: true }
  end
end
"##,
        ),
    ]);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected 0 errors for restore_attributes, upcase_first/downcase_first, and format: false"
    );

    let flat = flatten_routes(&app);
    let fmt_pattern = |path_needle: &str| {
        let route = flat
            .iter()
            .find(|r| r.path == path_needle)
            .unwrap_or_else(|| panic!("missing flattened route {path_needle}"));
        route
            .seg_patterns
            .iter()
            .find(|(k, _)| k == "format")
            .map(|(_, v)| v.clone())
    };

    assert_eq!(
        fmt_pattern("/github/repos/:owner/:repo/commit").as_deref(),
        Some(NEVER)
    );
    assert_ne!(
        fmt_pattern("/github/repos/:owner/:repo/raw").as_deref(),
        Some(NEVER),
        "explicit inner format: \"json\" should override outer format: false"
    );
    assert_eq!(fmt_pattern("/api/ping").as_deref(), Some(NEVER));
    assert_eq!(fmt_pattern("/sites/:id").as_deref(), Some(NEVER));
}

#[test]
fn upcase_first_and_downcase_first_lower_to_active_support_runtime() {
    let mut app = app_from_files(&[
        (
            "db/schema.rb",
            r##"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
  end
end
"##,
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/ping", to: "sites#show"
end
"##,
        ),
        (
            "app/models/formatter.rb",
            r##"
class Formatter
  def self.format_pair
    ["hello".upcase_first, "WORLD".downcase_first]
  end
end
"##,
        ),
        (
            "app/controllers/sites_controller.rb",
            r##"
class SitesController < ApplicationController
  def show
    render plain: Formatter.format_pair.join("/")
  end
end
"##,
        ),
    ]);

    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let formatter = app
        .library_classes
        .iter()
        .find(|lc| lc.name.0.as_str() == "Formatter")
        .expect("lowered Formatter library class");
    let format_pair = formatter
        .methods
        .iter()
        .find(|m| m.name.as_str() == "format_pair")
        .expect("format_pair method");
    assert!(
        has_call(&format_pair.body, "ActiveSupport", "upcase_first"),
        "expected ActiveSupport.upcase_first call in lowered body"
    );
    assert!(
        has_call(&format_pair.body, "ActiveSupport", "downcase_first"),
        "expected ActiveSupport.downcase_first call in lowered body"
    );
}
