//! A filter's `only:`/`except:` value, when it is NOT a literal Symbol/
//! String or an array of them — `before_action :reject, only:
//! some_method` (Rails calls `some_method` at class-definition time and
//! scopes to whatever action names it returns; `skip_before_action
//! :verify_authenticity_token, only: some_method` — same shape, but
//! disabling CSRF verification on the wrong actions is the sharper
//! failure).
//!
//! `symbol_list_value` reads a non-literal node as an empty list — it
//! has no array or symbol/string shape to extract — and
//! `before_filter_applies`/`cond_from_guards` read an empty `only`/
//! `except` as "every action", not "unknown". So the filter silently
//! applied everywhere instead of refusing a scope the ingester cannot
//! read. `is_recognized_scope_value` (`ingest/controller.rs`) names the
//! shapes it CAN read — a literal Symbol, a literal String, or an array
//! of only those — and `parse_filter_call`/`parse_forgery_macro` refuse
//! the call rather than guess when `only:`/`except:` is anything else.
//!
//! Independent of `with_options` composing (`controller_with_options.rs`
//! pins the with_options-merged version of this same gap down
//! separately): this is the same `parse_filter_call` a plain,
//! unwrapped `before_action`/`skip_before_action`/`protect_from_forgery`
//! call reaches.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::dialect::{ControllerBodyItem, Filter};
use roundhouse::ingest::ingest_app_from_tree;

fn tree(controller_body: &str) -> HashMap<PathBuf, Vec<u8>> {
    let controller = format!(
        "class WidgetsController < ApplicationController\n  def index\n    head :ok\n  end\n\n  def show\n    head :ok\n  end\n\n{controller_body}\nend\n"
    );
    [
        ("db/schema.rb".to_string(), "ActiveRecord::Schema.define do\nend\n".to_string()),
        (
            "config/routes.rb".to_string(),
            "Rails.application.routes.draw do\n  get \"/widgets\" => \"widgets#index\"\n  get \"/widgets/:id\" => \"widgets#show\"\nend\n".to_string(),
        ),
        (
            "app/controllers/application_controller.rb".to_string(),
            "class ApplicationController < ActionController::Base\nend\n".to_string(),
        ),
        ("app/controllers/widgets_controller.rb".to_string(), controller),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.into_bytes()))
    .collect()
}

/// The `Filter` body items of `WidgetsController`, in source order, from
/// a strict ingest (panics on any gap).
fn filters(controller_body: &str) -> Vec<Filter> {
    let app = ingest_app_from_tree(tree(controller_body)).expect("strict ingest");
    app.controllers
        .iter()
        .find(|c| c.name.0.as_str() == "WidgetsController")
        .expect("WidgetsController ingested")
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter.clone()),
            _ => None,
        })
        .collect()
}

fn strict_error(controller_body: &str) -> String {
    match ingest_app_from_tree(tree(controller_body)) {
        Ok(_) => panic!("strict ingest accepted a non-literal only:/except::\n{controller_body}"),
        Err(err) => err.to_string(),
    }
}

fn survey_gaps(controller_body: &str) -> Vec<String> {
    roundhouse::ingest::survey::activate();
    let _ = ingest_app_from_tree(tree(controller_body)).expect("survey ingest tolerates gaps");
    roundhouse::ingest::survey::drain().iter().map(|g| format!("{g:?}")).collect()
}

#[test]
fn a_non_literal_only_on_a_plain_before_action_is_refused() {
    for body in [
        "  before_action :reject, only: some_method\n\n  def reject\n    head :unauthorized\n  end\n",
        "  before_action :reject, only: SOME_CONST\n\n  def reject\n    head :unauthorized\n  end\n",
    ] {
        let err = strict_error(body);
        assert!(
            err.contains("`before_action` `only:` is not a literal Symbol/String or an array of them"),
            "{body}\n=> {err}"
        );
        let gaps = survey_gaps(body);
        assert!(
            gaps.iter().any(|g| g.contains("`before_action` `only:` is not a literal Symbol/String")),
            "{body}\n=> {gaps:#?}"
        );
    }
}

#[test]
fn a_non_literal_except_on_a_plain_before_action_is_refused_the_same_way() {
    let body =
        "  before_action :reject, except: some_method\n\n  def reject\n    head :unauthorized\n  end\n";
    let err = strict_error(body);
    assert!(
        err.contains("`before_action` `except:` is not a literal Symbol/String or an array of them"),
        "{body}\n=> {err}"
    );
}

/// The sharper failure: a `skip_before_action` whose scope can't be read
/// would otherwise skip the filter on every action instead of just the
/// ones named, silently disabling whatever it guards more broadly than
/// the source said.
#[test]
fn skip_before_action_with_a_non_literal_only_is_also_refused() {
    let body = "  skip_before_action :some_inherited_filter, only: some_method\n";
    let err = strict_error(body);
    assert!(
        err.contains("`skip_before_action` `only:` is not a literal Symbol/String or an array of them"),
        "{body}\n=> {err}"
    );
}

/// `protect_from_forgery`/`skip_forgery_protection` read `only:`/
/// `except:` through the same `symbol_list_value` call, inside
/// `parse_forgery_macro` rather than `parse_filter_call`'s own loop —
/// same bug, same fix.
#[test]
fn protect_from_forgery_with_a_non_literal_only_is_refused() {
    let body = "  protect_from_forgery with: :exception, only: some_method\n";
    let err = strict_error(body);
    assert!(
        err.contains("`protect_from_forgery` `only:` is not a literal Symbol/String or an array of them"),
        "{body}\n=> {err}"
    );
}

/// Literal shapes are unaffected: a bare Symbol, a String (Rails reads
/// either the same way), and an array of Symbols all still scope and
/// apply exactly as before.
#[test]
fn literal_scope_shapes_still_apply_correctly() {
    let symbol_only =
        filters("  before_action :reject, only: :show\n\n  def reject\n    head :unauthorized\n  end\n");
    assert_eq!(
        symbol_only[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show"],
        "{:#?}",
        symbol_only[0]
    );

    let string_only = filters(
        "  before_action :reject, only: \"show\"\n\n  def reject\n    head :unauthorized\n  end\n",
    );
    assert_eq!(
        string_only[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show"],
        "{:#?}",
        string_only[0]
    );

    let array_only = filters(
        "  before_action :reject, only: [:index, :show]\n\n  def reject\n    head :unauthorized\n  end\n",
    );
    assert_eq!(
        array_only[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["index", "show"],
        "{:#?}",
        array_only[0]
    );

    let except_array = filters(
        "  before_action :reject, except: [:index]\n\n  def reject\n    head :unauthorized\n  end\n",
    );
    assert_eq!(
        except_array[0].except.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["index"],
        "{:#?}",
        except_array[0]
    );
}

/// Same gap, reached through a concern's `included do` block instead of
/// a plain controller body: `ingest_concern_filters` (`library_class.rs`)
/// runs `parse_filter_call` over every statement inside `included do
/// ... end` and used to hand its `Err` straight to `survey::record`,
/// which is a no-op outside survey mode — so in strict mode the
/// unreadable scope silently vanished (as if the `before_action` were
/// never there) instead of failing ingest the way the same call written
/// directly in the controller does.
fn concern_tree(included_do_body: &str) -> HashMap<PathBuf, Vec<u8>> {
    let concern = format!(
        "module Guarded\n  extend ActiveSupport::Concern\n\n  included do\n{included_do_body}\n  end\nend\n"
    );
    let controller = "class WidgetsController < ApplicationController\n  include Guarded\n\n  def index\n    head :ok\n  end\n\n  def show\n    head :ok\n  end\n\n  def reject\n    head :unauthorized\n  end\nend\n".to_string();
    [
        ("db/schema.rb".to_string(), "ActiveRecord::Schema.define do\nend\n".to_string()),
        (
            "config/routes.rb".to_string(),
            "Rails.application.routes.draw do\n  get \"/widgets\" => \"widgets#index\"\n  get \"/widgets/:id\" => \"widgets#show\"\nend\n".to_string(),
        ),
        (
            "app/controllers/application_controller.rb".to_string(),
            "class ApplicationController < ActionController::Base\nend\n".to_string(),
        ),
        ("app/controllers/concerns/guarded.rb".to_string(), concern),
        ("app/controllers/widgets_controller.rb".to_string(), controller),
    ]
    .into_iter()
    .map(|(p, c)| (PathBuf::from(p), c.into_bytes()))
    .collect()
}

fn concern_strict_error(included_do_body: &str) -> String {
    match ingest_app_from_tree(concern_tree(included_do_body)) {
        Ok(_) => {
            panic!("strict ingest accepted a non-literal only:/except: inside a concern's included do:\n{included_do_body}")
        }
        Err(err) => err.to_string(),
    }
}

fn concern_survey_gaps(included_do_body: &str) -> Vec<String> {
    roundhouse::ingest::survey::activate();
    let _ =
        ingest_app_from_tree(concern_tree(included_do_body)).expect("survey ingest tolerates gaps");
    roundhouse::ingest::survey::drain().iter().map(|g| format!("{g:?}")).collect()
}

#[test]
fn a_non_literal_only_inside_a_concerns_included_do_is_refused() {
    let body = "    before_action :reject, only: some_method\n";
    let err = concern_strict_error(body);
    assert!(
        err.contains("`before_action` `only:` is not a literal Symbol/String or an array of them"),
        "{body}\n=> {err}"
    );

    let gaps = concern_survey_gaps(body);
    assert_eq!(
        gaps.len(),
        1,
        "expected exactly one recorded gap for the concern's unreadable scope, got:\n{gaps:#?}"
    );
    assert!(
        gaps[0].contains("`before_action` `only:` is not a literal Symbol/String"),
        "{body}\n=> {gaps:#?}"
    );
}

#[test]
fn a_non_literal_except_inside_a_concerns_included_do_is_refused_the_same_way() {
    let body = "    before_action :reject, except: some_method\n";
    let err = concern_strict_error(body);
    assert!(
        err.contains("`before_action` `except:` is not a literal Symbol/String or an array of them"),
        "{body}\n=> {err}"
    );

    let gaps = concern_survey_gaps(body);
    assert_eq!(
        gaps.len(),
        1,
        "expected exactly one recorded gap for the concern's unreadable scope, got:\n{gaps:#?}"
    );
    assert!(
        gaps[0].contains("`before_action` `except:` is not a literal Symbol/String"),
        "{body}\n=> {gaps:#?}"
    );
}

/// Class-body constants (`ADMIN_ACTIONS = %i[...].freeze`) and `*CONST` splats
/// defined earlier in the same controller resolve statically for `before_action`,
/// `skip_before_action`, `skip_forgery_protection`, `layout`, and `with_options`.
#[test]
fn class_body_constants_and_splats_resolve_for_filter_scopes() {
    let body = r#"
  ADMIN_ACTIONS = %i[grant revoke].freeze
  OWNER_ACTIONS = %i[transfer].freeze
  COMBINED = [:show, *ADMIN_ACTIONS].freeze

  before_action :require_admin, only: ADMIN_ACTIONS
  before_action :require_auth, except: [:index, *ADMIN_ACTIONS, *OWNER_ACTIONS]
  skip_before_action :require_auth, only: COMBINED
  skip_forgery_protection only: OWNER_ACTIONS
  layout "admin", only: ADMIN_ACTIONS

  def grant; head :ok; end
  def revoke; head :ok; end
  def transfer; head :ok; end
  def require_admin; end
  def require_auth; end
"#;
    let fs = filters(body);
    assert_eq!(fs.len(), 4, "{fs:#?}");
    assert_eq!(
        fs[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["grant", "revoke"]
    );
    assert_eq!(
        fs[1].except.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["index", "grant", "revoke", "transfer"]
    );
    assert_eq!(
        fs[2].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show", "grant", "revoke"]
    );
    assert_eq!(
        fs[3].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["transfer"]
    );
}

/// Fail-closed invariants: a constant defined *after* the filter, bound to a
/// dynamic expression, reassigned to a dynamic expression, or splatted when
/// undefined must still be refused rather than silently applied everywhere.
#[test]
fn dynamic_or_later_or_reassigned_constants_are_still_refused() {
    for body in [
        "  before_action :reject, only: LATER_CONST\n  LATER_CONST = %i[show].freeze\n  def reject; head :unauthorized; end\n",
        "  DYNAMIC = compute_actions\n  before_action :reject, only: DYNAMIC\n  def reject; head :unauthorized; end\n",
        "  REASSIGNED = %i[show].freeze\n  REASSIGNED = compute_actions\n  before_action :reject, only: REASSIGNED\n  def reject; head :unauthorized; end\n",
        "  KNOWN = %i[show].freeze\n  before_action :reject, except: [*KNOWN, *MISSING]\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(
            err.contains("is not a literal Symbol/String or an array of them"),
            "{body}\n=> {err}"
        );
    }
}

/// End-to-end runtime verification (Invariant 6): class-body constants and
/// `*CONST` splats in named `before_action`, block-form `before_action`, and
/// `rate_limit` produce zero check errors, zero survey gaps, and execute only
/// on the scoped actions at runtime.
#[test]
fn constant_and_splat_scopes_run_on_only_the_named_actions() {
    let controller = r##"class EditorsController < ApplicationController
  ADMIN_ACTIONS = %i[rotate grant].freeze
  OWNER_ACTIONS = %i[transfer].freeze
  GATED_ACTIONS = %i[grant transfer].freeze

  before_action(only: GATED_ACTIONS) { head :not_found if params[:gate] == "1" }
  before_action :require_editor, except: [:show, *ADMIN_ACTIONS, *OWNER_ACTIONS]
  before_action :require_admin, only: ADMIN_ACTIONS
  before_action :require_owner, only: OWNER_ACTIONS
  rate_limit to: 2, within: 1.minute,
    only: [*ADMIN_ACTIONS, *OWNER_ACTIONS],
    with: -> { head :too_many_requests }

  def show
    render plain: "show"
  end

  def edit
    render plain: "edit:#{@role}"
  end

  def rotate
    render plain: "rotate:#{@role}"
  end

  def grant
    render plain: "grant:#{@role}"
  end

  def transfer
    render plain: "transfer:#{@role}"
  end

  private

  def require_editor
    @role = "editor"
  end

  def require_admin
    @role = "admin"
  end

  def require_owner
    @role = "owner"
  end
end
"##;
    let routes = r##"Rails.application.routes.draw do
  get "/show", to: "editors#show"
  get "/edit", to: "editors#edit"
  post "/rotate", to: "editors#rotate"
  post "/grant", to: "editors#grant"
  post "/transfer", to: "editors#transfer"
end
"##;
    let app = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
            .write("config/routes.rb", routes)
            .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\n  skip_forgery_protection\nend\n")
            .write("app/controllers/editors_controller.rb", controller)
    };

    let errors = app().check_errors();
    assert!(errors.is_empty(), "check errors:\n{}", errors.join("\n"));

    let run = app().run_ruby(
        r##"
require_relative "app/controllers/editors_controller.rb"

def dispatch(action, params = {})
  c = EditorsController.new
  c.params = params
  c.request = ActionDispatch::Request.for({
    "REQUEST_METHOD" => "GET",
    "REMOTE_ADDR" => "127.0.0.1",
  })
  c.process_action(action)
  [c.status, c.body]
end

# Block-form before_action(only: GATED_ACTIONS) fires ONLY on :grant/:transfer,
# never on :show/:edit/:rotate.
raise "show gated" unless dispatch(:show, { "gate" => "1" }) == [200, "show"]
raise "edit gated" unless dispatch(:edit, { "gate" => "1" }) == [200, "edit:editor"]
raise "rotate gated" unless dispatch(:rotate, { "gate" => "1" }) == [200, "rotate:admin"]
raise "grant not gated" unless dispatch(:grant, { "gate" => "1" })[0] == 404
raise "transfer not gated" unless dispatch(:transfer, { "gate" => "1" })[0] == 404

# Reset cache and verify rate_limit(to: 2, only: [*ADMIN_ACTIONS, *OWNER_ACTIONS]):
# unscoped :show and :edit are never throttled; 3rd call across admin/owner actions hits 429.
Rails.cache.clear
4.times do
  raise "show throttled" unless dispatch(:show) == [200, "show"]
  raise "edit throttled" unless dispatch(:edit) == [200, "edit:editor"]
end
raise "1st rotate" unless dispatch(:rotate) == [200, "rotate:admin"]
raise "2nd grant" unless dispatch(:grant) == [200, "grant:admin"]
raise "3rd transfer should 429" unless dispatch(:transfer)[0] == 429
puts "filter scope constants passed"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("filter scope constants passed"), "{}", run.stdout);
}

#[test]
fn rooted_owner_qualified_compound_and_mutated_scope_constants_behave_soundly() {
    // 1. Rooted `::ACTIONS` must NOT resolve to a controller-local `ACTIONS`.
    let err = strict_error(
        "  ACTIONS = %i[show].freeze\n  before_action :reject, only: ::ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert!(err.contains("`before_action` `only:`"), "{err}");

    // 2. Owner-qualified static replacement updates the binding; dynamic replacement invalidates it.
    let updated = filters(
        "  ACTIONS = %i[index].freeze\n  WidgetsController::ACTIONS = %i[show].freeze\n  before_action :reject, only: WidgetsController::ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(
        updated[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show"],
    );
    let err = strict_error(
        "  ACTIONS = %i[index].freeze\n  WidgetsController::ACTIONS = dynamic_list\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert!(err.contains("`before_action` `only:`"), "{err}");

    // 3. Compound constant writes (`||=`, `+=`) invalidate any prior static binding.
    for op in ["||=", "+="] {
        let body = format!(
            "  ACTIONS = %i[index].freeze\n  ACTIONS {op} %i[show]\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n"
        );
        let err = strict_error(&body);
        assert!(err.contains("`before_action` `only:`"), "{op}: {err}");
    }

    // 4. Unfrozen array constants stay usable when unmutated, and are invalidated
    //    (along with their aliases) when mutated in place.
    let unmutated = filters(
        "  ACTIONS = %i[show]\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(
        unmutated[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show"],
    );
    let err = strict_error(
        "  ACTIONS = %i[show]\n  ALIAS = ACTIONS\n  ALIAS << :index\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert!(err.contains("`before_action` `only:`"), "{err}");
}

#[test]
fn append_and_prepend_callback_aliases_preserve_unfrozen_constant_scopes() {
    let body = r#"
  ACTIONS = %i[show]

  append_before_action :reject1, only: ACTIONS
  append_after_action :log_it, only: ACTIONS
  append_around_action :wrap1, only: ACTIONS
  prepend_around_action :wrap2, only: ACTIONS
  before_action :reject2, only: ACTIONS

  def reject1; head :unauthorized; end
  def reject2; head :unauthorized; end
  def log_it; end
  def wrap1; yield; end
  def wrap2; yield; end
"#;
    let fs = filters(body);
    assert_eq!(fs.len(), 5, "{fs:#?}");
    for f in &fs {
        assert_eq!(
            f.only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["show"],
            "{f:#?}"
        );
    }
}

#[test]
fn request_time_filter_block_bodies_do_not_invalidate_class_body_constants() {
    let body = r#"
  ACTIONS = %i[show]

  before_action only: ACTIONS do
    ACTIONS.clear
  end
  around_action only: ACTIONS do |_controller, block|
    ACTIONS.clear
    block.call
  end
  before_action :reject, only: ACTIONS, if: proc { ACTIONS.clear }
  rate_limit to: 2, within: 1.minute, only: ACTIONS

  def reject; head :unauthorized; end
"#;
    let fs = filters(body);
    // 1 lowered around_action block + 1 named before_action + 1 expanded rate_limit.
    assert_eq!(fs.len(), 3, "{fs:#?}");
    for f in &fs {
        assert_eq!(
            f.only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["show"],
            "{f:#?}"
        );
    }

    // Class-body-time blocks (such as `with_options` or `1.times`) DO execute
    // during class definition and must still invalidate mutated/rebound constants.
    for body in [
        "  ACTIONS = %i[show]\n  1.times { ACTIONS.clear }\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = %i[show].freeze\n  1.times { ACTIONS = %i[index].freeze }\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(err.contains("`before_action` `only:`"), "{body}\n=> {err}");
    }

    // In survey mode (where a non-composable `with_options` falls through as
    // Unknown), mutations or constant writes inside `with_options` still
    // invalidate `ACTIONS` for later filters and IR passes.
    for body in [
        "  ACTIONS = %i[show]\n  with_options only: ACTIONS do\n    ACTIONS.clear\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = %i[show].freeze\n  with_options only: ACTIONS do\n    ACTIONS = %i[index].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    ] {
        let gaps = survey_gaps(body);
        assert!(
            gaps.iter().any(|g| g.contains("`before_action` `only:`")),
            "{body}\n=> {gaps:#?}"
        );
    }
}

#[test]
fn conditional_and_composite_constant_writes_invalidate_prior_bindings_in_prism_and_ir() {
    for body in [
        "  ACTIONS = %i[show].freeze\n  if true\n    ACTIONS = %i[index].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = %i[show].freeze\n  if true\n    WidgetsController::ACTIONS = %i[index].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = %i[show].freeze\n  if true\n    ACTIONS, OTHER = %i[index].freeze, %i[show].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = %i[show].freeze\n  if true\n    ACTIONS ||= %i[index].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(
            err.contains("`before_action` `only:`"),
            "Prism path should refuse conditionally reassigned constant:\n{body}\n=> {err}"
        );
    }

    // IR path (`rate_limit` walking `Controller.body`): conditional reassignment
    // must invalidate `ACTIONS` rather than reusing the stale `[:show]` binding.
    for body in [
        "  ACTIONS = %i[show].freeze\n  if true\n    ACTIONS = %i[index].freeze\n  end\n  rate_limit to: 2, within: 1.minute, only: ACTIONS\n",
        "  ACTIONS = %i[show].freeze\n  if true\n    WidgetsController::ACTIONS = %i[index].freeze\n  end\n  rate_limit to: 2, within: 1.minute, only: ACTIONS\n",
        "  ACTIONS = %i[show]\n  1.times { ACTIONS.clear }\n  rate_limit to: 2, within: 1.minute, only: ACTIONS\n",
    ] {
        let fs = filters(body);
        assert!(
            fs.is_empty(),
            "IR path must not expand `rate_limit` with stale constant binding:\n{body}\n=> {fs:#?}"
        );
    }

    // Writing to another class's constant inside a conditional does NOT
    // invalidate this controller's own `ACTIONS`.
    let other_const = filters(
        "  ACTIONS = %i[show].freeze\n  if true\n    OtherController::ACTIONS = %i[index].freeze\n  end\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(
        other_const[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        vec!["show"],
    );
}

#[test]
fn shallow_freeze_on_string_array_and_unfrozen_scalar_string_track_mutability() {
    // Unmutated string-backed scopes still resolve while contents are known.
    let unmutated = filters(
        "  ACTIONS = [\"show\"].freeze\n  ACTION = \"index\"\n  before_action :reject, only: ACTIONS\n  after_action :reject, only: ACTION\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(unmutated.len(), 2, "{unmutated:#?}");
    assert_eq!(unmutated[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["show"]);
    assert_eq!(unmutated[1].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["index"]);

    // Frozen symbol lists and deeply frozen strings remain immutable across reads.
    let immutable = filters(
        "  SYM_ACTIONS = %i[show].freeze\n  FROZEN_STR = \"show\".freeze\n  DEEP_STRS = [\"show\".freeze].freeze\n  Rails.logger.info(SYM_ACTIONS)\n  Rails.logger.info(FROZEN_STR)\n  Rails.logger.info(DEEP_STRS)\n  before_action :reject_sym, only: SYM_ACTIONS\n  after_action :reject_str, only: FROZEN_STR\n  before_action :reject_deep, only: DEEP_STRS\n  def reject_sym; head :unauthorized; end\n  def reject_str; head :unauthorized; end\n  def reject_deep; head :unauthorized; end\n",
    );
    assert_eq!(immutable.len(), 3, "{immutable:#?}");

    // Mutating an element of a shallowly frozen string array or an unfrozen
    // scalar string invalidates the binding in both Prism and IR paths.
    for body in [
        "  ACTIONS = [\"show\"].freeze\n  ACTIONS[0].replace(\"index\")\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTION = \"show\"\n  ACTION.replace(\"index\")\n  before_action :reject, only: ACTION\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = [\"show\"].freeze\n  COPY = [*ACTIONS].freeze\n  ACTIONS[0].replace(\"index\")\n  before_action :reject, only: COPY\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(err.contains("`before_action` `only:`"), "{body}\n=> {err}");
    }

    for body in [
        "  ACTIONS = [\"show\"].freeze\n  ACTIONS[0].replace(\"index\")\n  rate_limit to: 2, within: 1.minute, only: ACTIONS\n",
        "  ACTION = \"show\"\n  ACTION.replace(\"index\")\n  rate_limit to: 2, within: 1.minute, only: ACTION\n",
    ] {
        let fs = filters(body);
        assert!(fs.is_empty(), "IR path must not reuse mutated string constant:\n{body}\n=> {fs:#?}");
    }
}

#[test]
fn proc_forwarded_to_class_body_call_invalidates_mutated_constant() {
    for body in [
        "  ACTIONS = [:show]\n  1.times(&proc { ACTIONS.clear })\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = [:show]\n  1.times(&-> { ACTIONS.clear })\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = [:show]\n  proc { ACTIONS.clear }.call\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(err.contains("`before_action` `only:`"), "{body}\n=> {err}");
    }

    // Request-time predicate proc remains deferred and does not invalidate.
    let deferred = filters(
        "  ACTIONS = [:show]\n  before_action :reject, only: ACTIONS, if: proc { ACTIONS.clear }\n  after_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(deferred.len(), 2, "{deferred:#?}");
}

#[test]
fn compound_operator_assignment_invalidates_aliases_while_rebind_preserves_them() {
    // `ACTIONS <<= :index` mutates the array referenced by `ALIAS_ACTIONS`.
    for body in [
        "  ACTIONS = [:show]\n  ALIAS_ACTIONS = ACTIONS\n  ACTIONS <<= :index\n  before_action :reject, only: ALIAS_ACTIONS\n  def reject; head :unauthorized; end\n",
        "  ACTIONS = [:show]\n  ALIAS_ACTIONS = ACTIONS\n  WidgetsController::ACTIONS <<= :index\n  before_action :reject, only: ALIAS_ACTIONS\n  def reject; head :unauthorized; end\n",
    ] {
        let err = strict_error(body);
        assert!(err.contains("`before_action` `only:`"), "{body}\n=> {err}");
    }

    for body in [
        "  ACTIONS = [:show]\n  ALIAS_ACTIONS = ACTIONS\n  ACTIONS <<= :index\n  rate_limit to: 2, within: 1.minute, only: ALIAS_ACTIONS\n",
        "  ACTIONS = [:show]\n  ALIAS_ACTIONS = ACTIONS\n  WidgetsController::ACTIONS <<= :index\n  rate_limit to: 2, within: 1.minute, only: ALIAS_ACTIONS\n",
    ] {
        let fs = filters(body);
        assert!(fs.is_empty(), "IR path must invalidate alias on `<<=`:\n{body}\n=> {fs:#?}");
    }

    // Ordinary replacement `ACTIONS = [:index]` leaves `ALIAS_ACTIONS` pointing
    // at the original `[:show]` array.
    let kept = filters(
        "  ACTIONS = [:show]\n  ALIAS_ACTIONS = ACTIONS\n  ACTIONS = [:index]\n  before_action :reject, only: ALIAS_ACTIONS\n  rate_limit to: 2, within: 1.minute, only: ALIAS_ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert_eq!(kept.len(), 2, "{kept:#?}");
    for f in &kept {
        assert_eq!(f.only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["show"]);
    }
}

#[test]
fn qualified_writes_resolve_lexically_against_enclosing_module_owner() {
    let make_namespaced = |controller_src: &str| -> HashMap<PathBuf, Vec<u8>> {
        [
            ("db/schema.rb".to_string(), "ActiveRecord::Schema.define do\nend\n".to_string()),
            (
                "config/routes.rb".to_string(),
                "Rails.application.routes.draw do\n  namespace :admin do\n    get \"/widgets\" => \"widgets#index\"\n    get \"/widgets/:id\" => \"widgets#show\"\n  end\nend\n".to_string(),
            ),
            (
                "app/controllers/application_controller.rb".to_string(),
                "class ApplicationController < ActionController::Base\nend\n".to_string(),
            ),
            ("app/controllers/admin/widgets_controller.rb".to_string(), controller_src.to_string()),
        ]
        .into_iter()
        .map(|(p, c)| (PathBuf::from(p), c.into_bytes()))
        .collect()
    };

    // Inside `module Admin; class WidgetsController`, `WidgetsController::ACTIONS`
    // resolves lexically to `Admin::WidgetsController::ACTIONS` — updating Prism
    // to `[:index]` (and never keeping stale `[:show]` in IR `rate_limit`).
    let nested_src = r#"module Admin
  class WidgetsController < ApplicationController
    def index; head :ok; end
    def show; head :ok; end
    def reject; head :unauthorized; end

    ACTIONS = [:show].freeze
    WidgetsController::ACTIONS = [:index].freeze
    before_action :reject, only: ACTIONS
    rate_limit to: 2, within: 1.minute, only: ACTIONS
  end
end
"#;
    let app = ingest_app_from_tree(make_namespaced(nested_src)).expect("strict ingest");
    let ctrl = app
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "Admin::WidgetsController")
        .expect("Admin::WidgetsController");
    let fs: Vec<&Filter> = ctrl
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        })
        .collect();
    assert_eq!(fs.len(), 1, "only before_action (updated to :index) should expand; rate_limit must not keep stale :show:\n{fs:#?}");
    assert_eq!(fs[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["index"]);

    // `Other::WidgetsController::ACTIONS` does NOT match by suffix alone.
    let other_prefix_src = r#"module Admin
  class WidgetsController < ApplicationController
    def index; head :ok; end
    def show; head :ok; end
    def reject; head :unauthorized; end

    ACTIONS = [:show].freeze
    Other::WidgetsController::ACTIONS = [:index].freeze
    before_action :reject, only: ACTIONS
  end
end
"#;
    let app2 = ingest_app_from_tree(make_namespaced(other_prefix_src)).expect("strict ingest");
    let ctrl2 = app2
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "Admin::WidgetsController")
        .expect("Admin::WidgetsController");
    let fs2: Vec<&Filter> = ctrl2
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        })
        .collect();
    assert_eq!(fs2[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["show"]);

    // Compact `class Admin::WidgetsController` does NOT have `Admin` in Module.nesting,
    // so `WidgetsController::ACTIONS` refers to `::WidgetsController`, not `Admin::WidgetsController`.
    let compact_src = r#"class Admin::WidgetsController < ApplicationController
  def index; head :ok; end
  def show; head :ok; end
  def reject; head :unauthorized; end

  ACTIONS = [:show].freeze
  WidgetsController::ACTIONS = [:index].freeze
  before_action :reject, only: ACTIONS
end
"#;
    let app3 = ingest_app_from_tree(make_namespaced(compact_src)).expect("strict ingest");
    let ctrl3 = app3
        .controllers
        .iter()
        .find(|c| c.name.0.as_str() == "Admin::WidgetsController")
        .expect("Admin::WidgetsController");
    let fs3: Vec<&Filter> = ctrl3
        .body
        .iter()
        .filter_map(|item| match item {
            ControllerBodyItem::Filter { filter, .. } => Some(filter),
            _ => None,
        })
        .collect();
    assert_eq!(fs3[0].only.iter().map(|s| s.as_str()).collect::<Vec<_>>(), vec!["show"]);

    // Dynamic owner `self::ACTIONS = ...` invalidates `ACTIONS` rather than keeping stale `:show`.
    let err = strict_error(
        "  ACTIONS = [:show].freeze\n  self::ACTIONS = [:index].freeze\n  before_action :reject, only: ACTIONS\n  def reject; head :unauthorized; end\n",
    );
    assert!(err.contains("`before_action` `only:`"), "self::ACTIONS must invalidate:\n{err}");
}
