//! Constant handlers (`with: RATE_LIMITED`, `by: KEY_FN`) and explicit
//! `scope: controller_path` on `rate_limit` declarations.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::dialect::ControllerBodyItem;
use roundhouse::ingest::{ingest_app_from_tree, survey, IngestError};

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

fn ingest_with_gaps(files: &[(&str, &str)]) -> (roundhouse::App, Vec<IngestError>) {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, s)| (PathBuf::from(p), s.as_bytes().to_vec()))
        .collect();
    survey::activate();
    let app = ingest_app_from_tree(tree).expect("ingest must succeed");
    let gaps = survey::drain();
    (app, gaps)
}

fn has_rate_limit_gap(gaps: &[IngestError]) -> bool {
    gaps.iter().any(|g| g.to_string().contains("rate_limit"))
}

#[test]
fn constant_with_and_controller_path_scope_expand_and_run_under_cruby() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let controller = r#"class TokensController < ApplicationController
  RATE_LIMITED = -> { render json: { error: "rate_limited" }, status: :too_many_requests }

  rate_limit to: 2, within: 1.minute, with: RATE_LIMITED, name: "tokens_ip", scope: controller_path
  rate_limit to: 1, within: 1.minute, with: RATE_LIMITED, name: "tokens_key", scope: self.controller_path,
    if: -> { params[:account].present? }, by: -> { params[:account] }

  def create
    render json: { ok: true }, status: :ok
  end
end
"#;
    let routes = "Rails.application.routes.draw do\n  resources :tokens, only: [:create]\nend\n";

    let (app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        ("app/controllers/tokens_controller.rb", controller),
        ("config/routes.rb", routes),
    ]);
    assert!(!has_rate_limit_gap(&gaps), "unexpected rate_limit gap: {gaps:?}");
    let ctrl = app
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "TokensController")
        .unwrap();
    let filters: Vec<_> = ctrl
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter.target.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(filters, vec!["rate_limit_tokens_ip", "rate_limit_tokens_key"]);

    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", app_ctrl)
        .write("app/controllers/tokens_controller.rb", controller)
        .write("config/routes.rb", routes)
        .run_ruby(
            r#"
def post_tokens(query = "")
  status, _headers, body = Main.run_rack({
    "REQUEST_METHOD" => "POST",
    "PATH_INFO" => "/tokens",
    "QUERY_STRING" => query,
    "REMOTE_ADDR" => "10.0.0.1",
    "rack.input" => StringIO.new(""),
  })
  [status, body.join]
end

s1, b1 = post_tokens("")
raise "req 1: #{s1} #{b1}" unless s1 == 200
s2, b2 = post_tokens("")
raise "req 2: #{s2} #{b2}" unless s2 == 200
s3, b3 = post_tokens("")
raise "req 3 should 429 with json, got #{s3} #{b3}" unless s3 == 429 && b3.include?("rate_limited")

# Different IP with account param hits the account limit on the 2nd request
status1, _, _ = Main.run_rack({
  "REQUEST_METHOD" => "POST", "PATH_INFO" => "/tokens", "QUERY_STRING" => "account=acct1",
  "REMOTE_ADDR" => "10.0.0.2", "rack.input" => StringIO.new(""),
})
raise "acct req 1: #{status1}" unless status1 == 200
status2, _, body2 = Main.run_rack({
  "REQUEST_METHOD" => "POST", "PATH_INFO" => "/tokens", "QUERY_STRING" => "account=acct1",
  "REMOTE_ADDR" => "10.0.0.2", "rack.input" => StringIO.new(""),
})
raise "acct req 2 should 429, got #{status2} #{body2.join}" unless status2 == 429 && body2.join.include?("rate_limited")
"#,
        )
        .assert_passes();
}

#[test]
fn shared_module_and_inherited_constants_and_symbol_handler_expand() {
    let shared = r#"module SharedLimits
  BY_KEY = -> { params[:key] }
  JSON_429 = -> { render json: { error: "slow" }, status: :too_many_requests }
  SYM_HANDLER = :respond_limited
end
"#;
    let app_ctrl = r#"class ApplicationController < ActionController::API
  INHERITED_LIMIT = SharedLimits::JSON_429
end
"#;
    let ctrl = r#"class ItemsController < ApplicationController
  rate_limit to: 5, within: 1.minute, with: INHERITED_LIMIT, by: SharedLimits::BY_KEY, name: "a"
  rate_limit to: 5, within: 1.minute, with: SharedLimits::SYM_HANDLER, name: "b"

  def create
    head :ok
  end

  private

  def respond_limited
    head :too_many_requests
  end
end
"#;
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\nend\n";
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/models/shared_limits.rb", shared),
        ("app/controllers/application_controller.rb", app_ctrl),
        ("app/controllers/items_controller.rb", ctrl),
        ("config/routes.rb", routes),
    ]);
    assert!(!has_rate_limit_gap(&gaps), "unexpected rate_limit gap: {gaps:?}");
}

#[test]
fn overridden_controller_path_keeps_scope_gap() {
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\nend\n";

    // Direct `def self.controller_path` override on the controller.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n"),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  def self.controller_path = 'custom'\n  rate_limit to: 5, within: 1.minute, scope: controller_path\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "overridden self.controller_path must keep gap: {gaps:?}");

    // Inherited `def self.controller_path` override on superclass.
    let (_app, gaps) = ingest_with_gaps(&[
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::API\n  def self.controller_path = 'base'\nend\n",
        ),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  rate_limit to: 5, within: 1.minute, scope: controller_path\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "inherited self.controller_path must keep gap: {gaps:?}");
}

#[test]
fn unsafe_constant_handlers_keep_rate_limit_gap() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\nend\n";

    // 1. Constant capturing an enclosing class-body local variable.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  msg = 'slow down'\n  RATE_LIMITED = -> { render plain: msg, status: :too_many_requests }\n  rate_limit to: 5, within: 1.minute, with: RATE_LIMITED\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "captured outer local must keep gap: {gaps:?}");

    // 2. Constant declared conditionally or reassigned.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  RATE_LIMITED = -> { head :too_many_requests }\n  RATE_LIMITED = -> { head :forbidden } if ENV['STRICT']\n  rate_limit to: 5, within: 1.minute, with: RATE_LIMITED\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "reassigned constant must keep gap: {gaps:?}");

    // 3. Cross-owner constant lambda reading an unrooted constant from its defining module.
    let (_app, gaps) = ingest_with_gaps(&[
        (
            "app/models/shared_limits.rb",
            "module SharedLimits\n  STATUS = :too_many_requests\n  RATE_LIMITED = -> { head STATUS }\nend\n",
        ),
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  rate_limit to: 5, within: 1.minute, with: SharedLimits::RATE_LIMITED\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "cross-owner unrooted constant in lambda must keep gap: {gaps:?}");

    // 4. Constant defined AFTER rate_limit on the same controller.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  rate_limit to: 5, within: 1.minute, with: RATE_LIMITED\n  RATE_LIMITED = -> { head :too_many_requests }\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "constant defined after rate_limit must keep gap: {gaps:?}");

    // 5. Conditional constant reassignment in a library module must stay unexpanded.
    let (_app, gaps) = ingest_with_gaps(&[
        (
            "app/models/shared_limits.rb",
            "module SharedLimits\n  H = -> { head :too_many_requests }\n  H = -> { head :forbidden } if ENV['STRICT']\nend\n",
        ),
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  rate_limit to: 5, within: 1.minute, with: SharedLimits::H\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "conditional library constant write must keep gap: {gaps:?}");
}

#[test]
fn extended_module_ancestors_and_library_superclass_concerns_block_controller_path_scope() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\nend\n";

    // Extended module includes another module that overrides `controller_path`.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/models/path_override.rb", "module PathOverride\n  def controller_path\n    'custom'\n  end\nend\n"),
        ("app/models/wrapper.rb", "module Wrapper\n  include PathOverride\nend\n"),
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  extend Wrapper\n  rate_limit to: 5, within: 1.minute, scope: controller_path\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "extended module ancestor controller_path must keep gap: {gaps:?}");

    // Extended module whose ancestors do NOT define `controller_path` still expands.
    let (_app, gaps) = ingest_with_gaps(&[
        ("app/models/benign_leaf.rb", "module BenignLeaf\n  def tag_name\n    'ok'\n  end\nend\n"),
        ("app/models/benign_wrapper.rb", "module BenignWrapper\n  include BenignLeaf\nend\n"),
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  extend BenignWrapper\n  rate_limit to: 5, within: 1.minute, scope: controller_path\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(!has_rate_limit_gap(&gaps), "benign extended module should still expand: {gaps:?}");

    // Library superclass includes a concern providing `ClassMethods#controller_path`.
    let (_app, gaps) = ingest_with_gaps(&[
        (
            "app/models/path_concern.rb",
            "module PathConcern\n  extend ActiveSupport::Concern\n  class_methods do\n    def controller_path\n      'custom_base'\n    end\n  end\nend\n",
        ),
        (
            "lib/base_library_controller.rb",
            "class BaseLibraryController < ActionController::API\n  include PathConcern\nend\n",
        ),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < BaseLibraryController\n  rate_limit to: 5, within: 1.minute, scope: controller_path\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "library superclass concern ClassMethods#controller_path must keep gap: {gaps:?}");
}

#[test]
fn qualified_const_write_on_other_controller_does_not_block_sibling_binding() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\n  resources :others, only: [:create]\nend\n";
    let (app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/others_controller.rb",
            "class OthersController < ApplicationController\n  def create\n    OthersController.const_set(:H, -> { head :forbidden })\n    head :ok\n  end\nend\n",
        ),
        (
            "app/controllers/items_controller.rb",
            "class ItemsController < ApplicationController\n  H = -> { head :too_many_requests }\n  rate_limit to: 5, within: 1.minute, with: H, name: 'items_h'\n  def create; head :ok; end\nend\n",
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(!has_rate_limit_gap(&gaps), "const_set on OthersController must not block ItemsController::H: {gaps:?}");
    let ctrl = app.controllers.iter().find(|c| c.name.0.as_str() == "ItemsController").unwrap();
    let filters: Vec<_> = ctrl.body.iter().filter_map(|item| match item {
        ControllerBodyItem::Filter { filter, .. } => Some(filter.target.as_str()),
        _ => None,
    }).collect();
    assert_eq!(filters, vec!["rate_limit_items_h"]);
}

#[test]
fn lambda_boundary_next_is_rejected_without_blocking_sibling_plain_limit() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let routes = "Rails.application.routes.draw do\n  resources :items, only: [:create]\nend\n";
    let (app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        (
            "app/controllers/items_controller.rb",
            r#"class ItemsController < ApplicationController
  BAD_KEY = -> { next "account" }
  GOOD_KEY = -> { ["account"].map { |x| next x }.first }

  rate_limit to: 2, within: 1.minute, by: BAD_KEY, name: "bad"
  rate_limit to: 3, within: 1.minute, by: GOOD_KEY, name: "good"
  rate_limit to: 5, within: 1.minute, name: "plain"

  def create
    head :ok
  end
end
"#,
        ),
        ("config/routes.rb", routes),
    ]);
    assert!(has_rate_limit_gap(&gaps), "BAD_KEY with top-level next should keep its rate_limit gap");
    let ctrl = app.controllers.iter().find(|c| c.name.0.as_str() == "ItemsController").unwrap();
    let filters: Vec<_> = ctrl.body.iter().filter_map(|item| match item {
        ControllerBodyItem::Filter { filter, .. } => Some(filter.target.as_str()),
        _ => None,
    }).collect();
    assert_eq!(filters, vec!["rate_limit_good", "rate_limit_plain"]);
}

#[test]
fn nil_and_empty_string_by_keys_use_distinct_buckets_and_evaluate_once() {
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let controller = r#"class BucketsController < ApplicationController
  CALLS = [0]
  KEY = -> { CALLS[0] += 1; params[:account] }

  rate_limit to: 1, within: 1.minute, by: KEY, name: "acct"

  def create
    render json: { ok: true }, status: :ok
  end
end
"#;
    let routes = "Rails.application.routes.draw do\n  resources :buckets, only: [:create]\nend\n";
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", app_ctrl)
        .write("app/controllers/buckets_controller.rb", controller)
        .write("config/routes.rb", routes)
        .run_ruby(
            r#"
def post_bucket(query)
  status, _h, _b = Main.run_rack({
    "REQUEST_METHOD" => "POST",
    "PATH_INFO" => "/buckets",
    "QUERY_STRING" => query,
    "REMOTE_ADDR" => "10.0.0.1",
    "rack.input" => StringIO.new(""),
  })
  status
end

# Missing `account` -> nil bucket; `account=` -> "" bucket. They must not collide.
s_nil_1 = post_bucket("")
s_empty_1 = post_bucket("account=")
s_nil_2 = post_bucket("")
s_empty_2 = post_bucket("account=")
raise "expected [200, 200, 429, 429], got #{[s_nil_1, s_empty_1, s_nil_2, s_empty_2].inspect}" unless [s_nil_1, s_empty_1, s_nil_2, s_empty_2] == [200, 200, 429, 429]
raise "expected KEY to be evaluated once per request (4 total), got #{BucketsController::CALLS[0]}" unless BucketsController::CALLS[0] == 4
"#,
        )
        .assert_passes();
}

#[test]
fn acronym_controller_path_scope_matches_rails_inflection() {
    let inflections = r#"ActiveSupport::Inflector.inflections(:en) do |inflect|
  inflect.acronym "SSL"
end
"#;
    let app_ctrl = "class ApplicationController < ActionController::API\nend\n";
    let ssl_ctrl = r#"class SSLErrorsController < ApplicationController
  rate_limit to: 1, within: 1.minute, scope: controller_path, name: "shared"

  def create
    head :ok
  end
end
"#;
    let alias_ctrl = r#"class AlertsController < ApplicationController
  rate_limit to: 1, within: 1.minute, scope: "ssl_errors", name: "shared"

  def create
    head :ok
  end
end
"#;
    let routes = r#"Rails.application.routes.draw do
  post "/ssl_errors", to: "ssl_errors#create"
  post "/alerts", to: "alerts#create"
end
"#;
    // Also verify default inflections (without `inflect.acronym "SSL"`) still
    // split `SSLErrorsController` to `ssl_errors`, not `sslerrors`.
    let (app, gaps) = ingest_with_gaps(&[
        ("app/controllers/application_controller.rb", app_ctrl),
        ("app/controllers/ssl_errors_controller.rb", ssl_ctrl),
        ("config/routes.rb", routes),
    ]);
    assert!(!has_rate_limit_gap(&gaps), "unexpected rate_limit gap: {gaps:?}");
    let ctrl = app.controllers.iter().find(|c| c.name.0.as_str() == "SSLErrorsController").unwrap();
    let method_body = ctrl
        .actions()
        .find(|a| a.name.as_str() == "rate_limit_shared")
        .map(|a| format!("{:?}", a.body))
        .expect("synthesized rate_limit_shared action");
    assert!(
        method_body.contains("rate-limit:ssl_errors:shared:"),
        "expected Rails-inflected ssl_errors key, got: {method_body}"
    );

    emit_and_run::empty_app()
        .write("config/initializers/inflections.rb", inflections)
        .write("app/controllers/application_controller.rb", app_ctrl)
        .write("app/controllers/ssl_errors_controller.rb", ssl_ctrl)
        .write("app/controllers/alerts_controller.rb", alias_ctrl)
        .write("config/routes.rb", routes)
        .run_ruby(
            r#"
def post_path(path)
  status, _h, _b = Main.run_rack({
    "REQUEST_METHOD" => "POST",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "REMOTE_ADDR" => "10.0.0.9",
    "rack.input" => StringIO.new(""),
  })
  status
end

s1 = post_path("/ssl_errors")
s2 = post_path("/alerts")
raise "expected SSLErrorsController and scope 'ssl_errors' to share one budget [200, 429], got #{[s1, s2].inspect}" unless [s1, s2] == [200, 429]
"#,
        )
        .assert_passes();
}
