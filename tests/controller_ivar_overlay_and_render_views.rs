//! Tests for:
//! 1. Transitive `before_action` ivar overlay never clobbering concrete Pass-B
//!    controller-wide bindings with open (`Ty::Var`) placeholders harvested in
//!    Pass A (e.g. `return @owner if defined?(@owner); @owner = @site.owned_by?`).
//! 2. Helper-delegated and positional `render :show` view-target discovery so
//!    ivars written by a helper chain (`update` -> `handle_failure` ->
//!    `render_listing` -> `render :show`) seed the rendered template and its
//!    partials.

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer, DiagnosticKind};

fn app_from_files(files: &[(&str, &str)]) -> roundhouse::App {
    let tree: HashMap<PathBuf, Vec<u8>> = files
        .iter()
        .map(|(p, c)| (PathBuf::from(p), c.as_bytes().to_vec()))
        .collect();
    let mut app = roundhouse::ingest::ingest_app_from_tree(tree).expect("ingest tree");
    Analyzer::new(&app).analyze(&mut app);
    app
}

fn ivar_unresolved_names(app: &roundhouse::App) -> Vec<String> {
    diagnose(app)
        .into_iter()
        .filter_map(|d| match d.kind {
            DiagnosticKind::IvarUnresolved { name } => Some(name.as_str().to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn transitive_before_action_does_not_clobber_memoized_controller_ivars() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r#"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
    t.string "owner_email"
  end
end
"#,
        ),
        (
            "config/routes.rb",
            r#"
Rails.application.routes.draw do
  get "/sites/:slug", to: "site_editor#show"
  post "/sites/:slug", to: "site_editor#update"
end
"#,
        ),
        (
            "app/models/site.rb",
            r#"
class Site < ApplicationRecord
  def owned_by?(email)
    owner_email == email
  end

  def editable_by?(email)
    owned_by?(email)
  end
end
"#,
        ),
        (
            "app/controllers/site_editor_controller.rb",
            r#"
class SiteEditorController < ApplicationController
  before_action :set_site
  before_action :require_auth, except: [:show]

  def show
    owner?
    editor?
  end

  def update
    head :ok
  end

  private

  def set_site
    @site = Site.find_by(slug: params[:slug])
    redirect_to "/" unless @site
  end

  def owner?
    return @owner if defined?(@owner)
    @owner = @site.owned_by?(session[:email])
  end

  def editor?
    return @editor if defined?(@editor)
    owner?
    @editor = @site.editable_by?(session[:email])
  end

  def require_auth
    return if editor?
    head :forbidden
  end
end
"#,
        ),
        (
            "app/views/site_editor/show.html.erb",
            r#"<% if @owner %>owner<% end %><% if @editor %>editor<% end %>"#,
        ),
    ]);

    assert_eq!(
        ivar_unresolved_names(&app),
        Vec::<String>::new(),
        "expected @owner and @editor to resolve without ivar_unresolved"
    );
}

#[test]
fn helper_delegated_positional_render_seeds_view_and_partial_ivars() {
    let app = app_from_files(&[
        (
            "db/schema.rb",
            r#"
ActiveRecord::Schema[8.0].define(version: 1) do
  create_table "sites" do |t|
    t.string "slug", null: false
  end
end
"#,
        ),
        (
            "config/routes.rb",
            r#"
Rails.application.routes.draw do
  get "/sites/:slug", to: "site_editor#show"
  post "/sites/:slug/cred", to: "site_editor#save_cred"
end
"#,
        ),
        (
            "app/models/site.rb",
            r#"
class Site < ApplicationRecord
end
"#,
        ),
        (
            "app/controllers/site_editor_controller.rb",
            r#"
class SiteEditorController < ApplicationController
  before_action :set_site

  def show
    render_listing
  end

  def save_cred
    handle_failure("invalid token", "app")
  end

  private

  def set_site
    @site = Site.find_by(slug: params[:slug])
  end

  def handle_failure(message, mode)
    @cred_failure = message
    @cred_typed = { mode: mode }
    render_listing(status: 422)
  end

  def render_listing(status: :ok)
    @unlocked = true
    render :show, status: status
  end
end
"#,
        ),
        (
            "app/views/site_editor/show.html.erb",
            r#"
<% if @cred_failure %><strong><%= @cred_failure %></strong><% end %>
<%= render "form" %>
"#,
        ),
        (
            "app/views/site_editor/_form.html.erb",
            r#"<% typed = @cred_typed || {} %><%= typed[:mode] %>"#,
        ),
    ]);

    assert_eq!(
        ivar_unresolved_names(&app),
        Vec::<String>::new(),
        "expected @cred_failure and @cred_typed to seed site_editor/show and _form"
    );
}

#[test]
fn class_side_calls_do_not_contaminate_instance_helper_render_views() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r#"
Rails.application.routes.draw do
  get "/items/details", to: "items#details"
  post "/items/ping", to: "items#ping"
end
"#,
        ),
        (
            "app/controllers/items_controller.rb",
            r#"
class ItemsController < ApplicationController
  def details
    @payload = "ok"
    audit
  end

  def ping
    @payload = 1
    self.class.audit
    head :ok
  end

  private

  def audit
    render :details
  end
end
"#,
        ),
        (
            "app/views/items/details.html.erb",
            r#"<%= @payload.upcase %>"#,
        ),
    ]);

    let view = app
        .views
        .iter()
        .find(|v| v.name.as_str() == "items/details")
        .expect("items/details view");
    let view_debug = format!("{:#?}", view.body);
    assert!(
        !view_debug.contains("Int"),
        "expected self.class.audit in ping not to contaminate items/details @payload with Int:\n{view_debug}"
    );
}

#[test]
fn inherited_helper_explicit_self_call_seeds_child_render_view() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r#"
Rails.application.routes.draw do
  get "/child/details", to: "child#show"
end
"#,
        ),
        (
            "app/controllers/base_pages_controller.rb",
            r#"
class BasePagesController < ApplicationController
  private

  def delegate_render
    self.finish_page
  end

  def finish_page
    render :details
  end
end
"#,
        ),
        (
            "app/controllers/child_controller.rb",
            r#"
class ChildController < BasePagesController
  def show
    @notice = "hello"
    delegate_render
  end
end
"#,
        ),
        (
            "app/views/child/details.html.erb",
            r#"<%= @notice %>"#,
        ),
    ]);

    assert_eq!(
        ivar_unresolved_names(&app),
        Vec::<String>::new(),
        "expected inherited helper calling self.finish_page to seed child/details with @notice"
    );
}

#[test]
fn instance_eval_on_other_object_does_not_contaminate_controller_render_view() {
    let app = app_from_files(&[
        (
            "config/routes.rb",
            r#"
Rails.application.routes.draw do
  get "/items/details", to: "items#details"
  get "/items/ping", to: "items#ping"
end
"#,
        ),
        (
            "app/models/other_auditor.rb",
            r#"
class OtherAuditor
  def audit
    "other"
  end
end
"#,
        ),
        (
            "app/controllers/items_controller.rb",
            r#"
class ItemsController < ApplicationController
  def details
    @payload = "safe"
    render :details
  end

  def ping
    @payload = 1
    OtherAuditor.new.instance_eval { self.audit }
    head :ok
  end

  private

  def audit
    render :details
  end
end
"#,
        ),
        (
            "app/views/items/details.html.erb",
            r#"<%= @payload.upcase %>"#,
        ),
    ]);

    let view = app
        .views
        .iter()
        .find(|v| v.name.as_str() == "items/details")
        .expect("items/details view");
    let view_debug = format!("{:#?}", view.body);
    assert!(
        !view_debug.contains("Int"),
        "expected OtherAuditor.new.instance_eval {{ self.audit }} not to contaminate items/details @payload with Int:\n{view_debug}"
    );
}
