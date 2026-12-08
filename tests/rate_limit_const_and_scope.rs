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
}
