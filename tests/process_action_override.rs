//! Controllers that define their own `def process_action(...)` hook around
//! `super` (e.g., to override `action_dispatch.parameter_filter` via
//! `request.set_header` before dispatch) must chain into Roundhouse's
//! synthesized dispatcher rather than colliding with it.

#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/scratch.rs"]
mod scratch;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

fn emit_controller(controller: &str) -> (String, String) {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/post.rb"),
            b"class Post < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw do\n  resources :posts, only: [:index, :show]\nend\n".to_vec(),
        ),
        (PathBuf::from("app/controllers/posts_controller.rb"), controller.as_bytes().to_vec()),
    ]
    .into_iter()
    .collect();
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let emitted = ruby::emit_spinel(&app);
    let rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("posts_controller.rb"))
        .map(|f| f.content.clone())
        .expect("posts_controller.rb emitted");
    let rbs = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("posts_controller.rbs"))
        .map(|f| f.content.clone())
        .expect("posts_controller.rbs emitted");
    (rb, rbs)
}

#[test]
fn forwarding_process_action_override_chains_to_internal_dispatcher_without_duplicate_rbs() {
    let (rb, rbs) = emit_controller(
        r#"class PostsController < ActionController::API
  PARAMETER_FILTER = [ // ].freeze

  def index
    render plain: request.get_header("action_dispatch.parameter_filter").inspect
  end

  private

  def process_action(...)
    request.set_header("action_dispatch.parameter_filter", PARAMETER_FILTER)
    super
  end
end
"#,
    );
    assert_eq!(
        rb.matches("def process_action(").count(),
        1,
        "expected exactly one process_action def:\n{rb}"
    );
    assert_eq!(
        rb.matches("def _roundhouse_process_action(").count(),
        1,
        "expected synthesized dispatcher renamed to _roundhouse_process_action:\n{rb}"
    );
    assert!(
        rb.contains("_roundhouse_process_action("),
        "expected super rewritten to _roundhouse_process_action:\n{rb}"
    );
    assert!(
        !rb.contains("\n    super\n"),
        "raw super must not remain in process_action:\n{rb}"
    );
    assert_eq!(
        rbs.matches("def process_action:").count(),
        1,
        "expected single process_action signature in RBS:\n{rbs}"
    );
    assert!(
        rbs.contains("def process_action: (Symbol ") && rbs.contains(") -> nil"),
        "expected (Symbol) -> nil signature for process_action:\n{rbs}"
    );
    assert_eq!(
        rbs.matches("def _roundhouse_process_action:").count(),
        1,
        "expected _roundhouse_process_action signature in RBS:\n{rbs}"
    );
}

#[test]
fn named_and_post_super_process_action_override_normalizes_return_type_to_nil() {
    let (rb, rbs) = emit_controller(
        r#"class PostsController < ActionController::API
  def index
    head :ok
  end

  private

  def process_action(method_name, *args)
    request.set_header("custom.action", method_name.to_s)
    super
    @finished = true
  end
end
"#,
    );
    assert_eq!(rb.matches("def process_action(method_name)").count(), 1, "{rb}");
    assert!(rb.contains("_roundhouse_process_action(method_name)"), "{rb}");
    assert!(
        rb.contains("@finished = true\n    nil\n  end"),
        "trailing nil keeps -> nil return contract valid on strict targets:\n{rb}"
    );
    assert_eq!(rbs.matches("def process_action: (Symbol method_name) -> nil").count(), 1, "{rbs}");
}

#[test]
fn rest_arg_process_action_override_preserves_args_reads() {
    let (rb, rbs) = emit_controller(
        r#"class PostsController < ActionController::API
  def index
    head :ok
  end

  private

  def process_action(*args)
    request.set_header("custom.first", args.first.to_s)
    super(*args)
  end
end
"#,
    );
    assert_eq!(rb.matches("def process_action(").count(), 1, "{rb}");
    assert!(rb.contains("args = [action_name]"), "rest array materialized when body reads it:\n{rb}");
    assert!(rb.contains("_roundhouse_process_action(args.first)"), "{rb}");
    assert_eq!(rbs.matches("def process_action:").count(), 1, "{rbs}");
}

#[test]
fn process_action_rest_capture_optional_defaults_and_splat_forwarding_run_end_to_end() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/post.rb"),
            b"class Post < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw do\n  get \"/cap\", to: \"capture#index\"\n  get \"/opt\", to: \"optional_default#index\"\n  get \"/mut\", to: \"mutating_splat#index\"\n  get \"/mut_show\", to: \"mutating_splat#show\"\n  get \"/tail\", to: \"tail_splat#index\"\nend\n".to_vec(),
        ),
        // Finding 1: `*action_name` collides with default dispatcher param name `action_name`.
        (
            PathBuf::from("app/controllers/capture_controller.rb"),
            br#"class CaptureController < ActionController::API
  def index
    render plain: "captured:#{request.get_header("custom.first")}"
  end

  private

  def process_action(*action_name)
    request.set_header("custom.first", action_name.first.to_s)
    super
  end
end
"#
            .to_vec(),
        ),
        // Finding 2: optional parameter default (`enabled = true`) materialized before body.
        (
            PathBuf::from("app/controllers/optional_default_controller.rb"),
            br#"class OptionalDefaultController < ActionController::API
  def index
    render plain: "enabled:#{request.get_header("custom.enabled")}"
  end

  private

  def process_action(method_name, enabled = true)
    request.set_header("custom.enabled", enabled.to_s)
    super
  end
end
"#
            .to_vec(),
        ),
        // Finding 3a: `*args` mutated before explicit `super(*args)` dispatches to new action.
        (
            PathBuf::from("app/controllers/mutating_splat_controller.rb"),
            br#"class MutatingSplatController < ActionController::API
  def index
    render plain: "ran:index"
  end

  def show
    render plain: "ran:show"
  end

  private

  def process_action(*args)
    args[0] = :show
    super(*args)
  end
end
"#
            .to_vec(),
        ),
        // Finding 3b: `(method_name, *args)` rest does NOT include routed action; `super(*args)` keeps forwarding `method_name`.
        (
            PathBuf::from("app/controllers/tail_splat_controller.rb"),
            br#"class TailSplatController < ActionController::API
  def index
    render plain: "tail:index"
  end

  private

  def process_action(method_name, *args)
    super(*args)
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let root = scratch::dir("rh_proc_action_edge");
    let src_dir = root.join("src");
    let out_dir = root.join("out");
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    let (emitted_res, diags) = roundhouse::emit::diagnostics::scope(|| {
        roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby)
    });
    let errors: Vec<_> = diags
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(errors.is_empty(), "unexpected emit errors: {errors:?}");
    let emitted = emitted_res.expect("target_files");
    roundhouse::project::write_to_dir(&emitted, &out_dir).expect("write_to_dir");

    let script = r##"
require_relative "runtime/action_controller"
require_relative "runtime/action_dispatch_request"
require_relative "app/controllers/capture_controller"
require_relative "app/controllers/optional_default_controller"
require_relative "app/controllers/mutating_splat_controller"
require_relative "app/controllers/tail_splat_controller"

def run(klass, action)
  c = klass.new
  c.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/" }, {})
  c.params = {}
  c.process_action(action)
  c.response.body
end

cap = run(CaptureController, :index)
raise "capture failed: #{cap.inspect}" unless cap == "captured:index"

opt = run(OptionalDefaultController, :index)
raise "optional default failed: #{opt.inspect}" unless opt == "enabled:true"

mut = run(MutatingSplatController, :index)
raise "mutating splat failed: #{mut.inspect}" unless mut == "ran:show"

tail = run(TailSplatController, :index)
raise "tail splat failed: #{tail.inspect}" unless tail == "tail:index"

puts "ALL_EDGE_CASES_OK"
"##;

    let mut cmd = std::process::Command::new("ruby");
    cmd.arg("-e").arg(script).current_dir(&out_dir);
    let Some(out) = prerequisite::output_of(&mut cmd) else {
        return;
    };
    assert!(
        out.status.success(),
        "ruby edge-case script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ALL_EDGE_CASES_OK"));
}

#[test]
fn process_action_override_and_request_headers_run_end_to_end_in_emitted_ruby() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/post.rb"),
            b"class Post < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw do\n  post \"/mcp\", to: \"mcp#handle\"\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/mcp_controller.rb"),
            br##"class McpController < ActionController::API
  PARAMETER_FILTER = [ // ].freeze

  def handle
    filtered = request.filtered_parameters
    render plain: "#{filtered["secret"]}|#{request.get_header("custom.seen")}"
  end

  private

  def process_action(...)
    request.set_header("action_dispatch.parameter_filter", PARAMETER_FILTER)
    request.set_header("custom.seen", "yes")
    super
  end
end
"##
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let root = scratch::dir("rh_proc_action_e2e");
    let src_dir = root.join("src");
    let out_dir = root.join("out");
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    let emitted = roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby)
        .expect("target_files");
    roundhouse::project::write_to_dir(&emitted, &out_dir).expect("write_to_dir");

    let script = r##"
require_relative "runtime/action_controller"
require_relative "runtime/action_dispatch_request"
require_relative "app/controllers/mcp_controller"

c = McpController.new
req = ActionDispatch::Request.new({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/mcp" }, { "secret" => "top-secret" })
c.request = req
c.params = { "secret" => "top-secret" }
c.process_action(:handle)
raise "unexpected body: #{c.response.body.inspect}" unless c.response.body == "[FILTERED]|yes"
raise "set_header must return value" unless req.set_header("custom.ret", "rv") == "rv"
raise "delete_header failed" unless req.delete_header("custom.seen") == "yes"
raise "header still present" unless req.get_header("custom.seen").nil?
puts "PROCESS_ACTION_OVERRIDE_OK"
"##;

    let mut cmd = std::process::Command::new("ruby");
    cmd.arg("-e").arg(script).current_dir(&out_dir);
    let Some(out) = prerequisite::output_of(&mut cmd) else {
        return;
    };
    assert!(
        out.status.success(),
        "ruby script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PROCESS_ACTION_OVERRIDE_OK"));
}

#[test]
fn process_action_review_regressions_run_end_to_end() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"body\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/post.rb"),
            b"class Post < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  get "/dup", to: "dup_defs#index"
  get "/chain", to: "child_hook#index"
  get "/inherit", to: "inherit_only#index"
  get "/actname", to: "act_name#index"
  get "/actname_show", to: "act_name#show"
  get "/missing", to: "missing_guard#nope"
  get "/missing_ok", to: "missing_guard#index"
  get "/collide", to: "collide_helper#index"
  get "/defsuper", to: "default_super#index"
  get "/fwdcall", to: "forward_call#index"
  get "/shadow", to: "block_shadow#index"
  get "/shadow_show", to: "block_shadow#show"
  get "/shadow_exp", to: "block_shadow_explicit#index"
  get "/shadow_exp_show", to: "block_shadow_explicit#show"
  get "/baresplat", to: "bare_mut_splat#index"
  get "/baresplat_show", to: "bare_mut_splat#show"
  get "/opassign", to: "op_assign_rest#index"
  get "/defactname", to: "default_act_name#index"
  get "/childattr", to: "child_attr_collide#index"
  get "/blockdef", to: "block_default_shadow#index"
  get "/blockdef_show", to: "block_default_shadow#show"
  get "/trailshadow", to: "trailing_rest_shadow#index"
  get "/trailshadow_show", to: "trailing_rest_shadow#show"
  get "/routedfilter", to: "routed_filter#index"
  get "/routedfilter_show", to: "routed_filter#show"
  get "/aroundorder", to: "around_order#index"
  get "/rf_var", to: "routed_filter_var#index"
  get "/rf_var_show", to: "routed_filter_var#show"
  get "/rf_default", to: "routed_filter_default#index"
  get "/rf_default_show", to: "routed_filter_default#show"
end
"#
            .to_vec(),
        ),
        // 1. Duplicate process_action definitions: last source def wins, no duplicate RBS.
        (
            PathBuf::from("app/controllers/dup_defs_controller.rb"),
            br#"class DupDefsController < ActionController::API
  def index
    render plain: request.get_header("dup.which").to_s
  end

  def process_action(name)
    request.set_header("dup.which", "first")
    super
  end

  def process_action(name)
    request.set_header("dup.which", "second")
    super
  end
end
"#
            .to_vec(),
        ),
        // 2. Parent + child process_action hook chain, plus sibling inheriting parent hook.
        (
            PathBuf::from("app/controllers/application_controller.rb"),
            br##"class ApplicationController < ActionController::API
  private

  def process_action(...)
    prev = request.get_header("chain.log").to_s
    request.set_header("chain.log", "#{prev}parent(#{action_name})>")
    super
  end
end
"##
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/child_hook_controller.rb"),
            br##"class ChildHookController < ApplicationController
  def index
    render plain: "#{request.get_header("chain.log")}action(#{action_name})"
  end

  private

  def process_action(name)
    request.set_header("chain.log", "child(#{action_name})>")
    super
  end
end
"##
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/inherit_only_controller.rb"),
            br##"class InheritOnlyController < ApplicationController
  def index
    render plain: "#{request.get_header("chain.log")}inherit(#{action_name})"
  end
end
"##
            .to_vec(),
        ),
        // 3. action_name set from route before hook, and preserved across super(:show).
        (
            PathBuf::from("app/controllers/act_name_controller.rb"),
            br##"class ActNameController < ActionController::API
  def index
    render plain: "wrong"
  end

  def show
    render plain: "#{request.get_header("an.before")}|#{action_name}"
  end

  private

  def process_action(name)
    request.set_header("an.before", action_name)
    super(:show)
    request.set_header("an.after", action_name)
  end
end
"##
            .to_vec(),
        ),
        // 3b. A hook's super(:show) leaves filters selecting on the routed action, as Rails' action_name does.
        (
            PathBuf::from("app/controllers/routed_filter_controller.rb"),
            br##"class RoutedFilterController < ActionController::API
  before_action :authenticate, only: :index
  before_action :mark_show, only: [:show]
  after_action :note_after, except: :index

  def index
    render plain: "wrong"
  end

  def show
    render plain: "#{request.get_header("rf.auth")}|#{request.get_header("rf.show")}"
  end

  private

  def authenticate
    request.set_header("rf.auth", "auth")
  end

  def mark_show
    request.set_header("rf.show", "show-filter")
  end

  def note_after
    request.set_header("rf.after", "after")
  end

  def process_action(name)
    super(:show)
  end
end
"##
            .to_vec(),
        ),
        // 3d. A variable or a default handing super another action selects filters by the routed one too.
        (
            PathBuf::from("app/controllers/routed_filter_var_controller.rb"),
            br##"class RoutedFilterVarController < ActionController::API
  before_action :authenticate, only: :index
  before_action :mark_show, only: [:show]

  def index
    render plain: "wrong"
  end

  def show
    render plain: "#{request.get_header("rf.auth")}|#{request.get_header("rf.show")}"
  end

  private

  def authenticate
    request.set_header("rf.auth", "auth")
  end

  def mark_show
    request.set_header("rf.show", "show-filter")
  end

  def process_action(name)
    name = :show
    super(name)
  end
end
"##
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/routed_filter_default_controller.rb"),
            br##"class RoutedFilterDefaultController < ActionController::API
  before_action :authenticate, only: :index
  before_action :mark_show, only: [:show]

  def index
    render plain: "wrong"
  end

  def show
    render plain: "#{request.get_header("rf.auth")}|#{request.get_header("rf.show")}"
  end

  private

  def authenticate
    request.set_header("rf.auth", "auth")
  end

  def mark_show
    request.set_header("rf.show", "show-filter")
  end

  def process_action(name, result = super(:show))
    result
  end
end
"##
            .to_vec(),
        ),
        // 3c. A hook that passes the action on keeps an own before callback inside an earlier around callback.
        (
            PathBuf::from("app/controllers/around_order_controller.rb"),
            br##"class AroundOrderController < ActionController::API
  around_action :wrap
  before_action :setup

  def index
    render plain: request.get_header("ao.log").to_s
  end

  private

  def wrap
    request.set_header("ao.log", "#{request.get_header("ao.log")}around>")
    yield
  end

  def setup
    request.set_header("ao.log", "#{request.get_header("ao.log")}before>")
  end

  def process_action(name)
    super
  end
end
"##
            .to_vec(),
        ),
        // 4. Missing routed action rejected with ActionNotFound before hook responds.
        (
            PathBuf::from("app/controllers/missing_guard_controller.rb"),
            br#"class MissingGuardController < ActionController::API
  def index
    render plain: "ok"
  end

  private

  def process_action(_name)
    render plain: "stopped-in-hook"
  end
end
"#
            .to_vec(),
        ),
        // 5. Existing private _roundhouse_process_action helper does not collide with dispatcher.
        (
            PathBuf::from("app/controllers/collide_helper_controller.rb"),
            br#"class CollideHelperController < ActionController::API
  def index
    render plain: "helper:#{_roundhouse_process_action}"
  end

  private

  def _roundhouse_process_action
    "user-helper"
  end

  def process_action(...)
    super
  end
end
"#
            .to_vec(),
        ),
        // 6. super inside materialized optional default is rewritten.
        (
            PathBuf::from("app/controllers/default_super_controller.rb"),
            br#"class DefaultSuperController < ActionController::API
  def index
    render plain: "from-default-super"
  end

  private

  def process_action(name, result = super(name))
    result
  end
end
"#
            .to_vec(),
        ),
        // 7. Forwarding `audit(...)` rewritten when forwarding formal is normalized.
        (
            PathBuf::from("app/controllers/forward_call_controller.rb"),
            br##"class ForwardCallController < ActionController::API
  def index
    render plain: "audited:#{request.get_header("fwd.audit")}"
  end

  private

  def audit(name)
    request.set_header("fwd.audit", name.to_s)
  end

  def process_action(...)
    audit(...)
    super
  end
end
"##
            .to_vec(),
        ),
        // 8a. Block param shadowing `name` keeps bare `super` bound to method param `:index`.
        (
            PathBuf::from("app/controllers/block_shadow_controller.rb"),
            br#"class BlockShadowController < ActionController::API
  def index
    render plain: "shadow-bare:index"
  end

  def show
    render plain: "shadow-bare:show"
  end

  private

  def process_action(name)
    [:show].each { |name| super }
  end
end
"#
            .to_vec(),
        ),
        // 8b. Explicit `super(name)` inside block intentionally reads block param `:show`.
        (
            PathBuf::from("app/controllers/block_shadow_explicit_controller.rb"),
            br#"class BlockShadowExplicitController < ActionController::API
  def index
    render plain: "shadow-exp:index"
  end

  def show
    render plain: "shadow-exp:show"
  end

  private

  def process_action(name)
    [:show].each { |name| super(name) }
  end
end
"#
            .to_vec(),
        ),
        // 9. Bare `super` after mutating `*args` forwards `:show`.
        (
            PathBuf::from("app/controllers/bare_mut_splat_controller.rb"),
            br#"class BareMutSplatController < ActionController::API
  def index
    render plain: "bare-mut:index"
  end

  def show
    render plain: "bare-mut:show"
  end

  private

  def process_action(*args)
    args[0] = :show
    super
  end
end
"#
            .to_vec(),
        ),
        // 10. OpAssign `args ||= mark` counts as a read of `*args` so `mark` is skipped.
        (
            PathBuf::from("app/controllers/op_assign_rest_controller.rb"),
            br##"class OpAssignRestController < ActionController::API
  def index
    render plain: "marked:#{request.get_header("op.marked") || "no"}"
  end

  private

  def mark
    request.set_header("op.marked", "yes")
    [:index]
  end

  def process_action(*args)
    args ||= mark
    super
  end
end
"##
            .to_vec(),
        ),
        // 13. Formal default reading `action_name` triggers action_name initialization.
        (
            PathBuf::from("app/controllers/default_act_name_controller.rb"),
            br##"class DefaultActNameController < ActionController::API
  def index
    render plain: request.get_header("dan.marker").to_s
  end

  private

  def process_action(name, marker = action_name)
    request.set_header("dan.marker", marker.to_s)
    super(name)
  end
end
"##
            .to_vec(),
        ),
        // 14. Child declaring attr_reader with internal hook/dispatcher names does not hijack parent chain.
        (
            PathBuf::from("app/controllers/child_attr_collide_controller.rb"),
            br##"class ChildAttrCollideController < ApplicationController
  attr_reader :_roundhouse_process_action_hook, :_roundhouse_process_action

  def index
    render plain: "#{request.get_header("chain.log")}attr-ok"
  end
end
"##
            .to_vec(),
        ),
        // 15. Block parameter default referencing earlier block param stays bound to block param when outer param is renamed.
        (
            PathBuf::from("app/controllers/block_default_shadow_controller.rb"),
            br##"class BlockDefaultShadowController < ActionController::API
  def index
    render plain: "idx:#{request.get_header("bds.sel")}"
  end

  def show
    render plain: "show:#{request.get_header("bds.sel")}"
  end

  private

  def process_action(name)
    [:show].each do |name, selected = name|
      request.set_header("bds.sel", selected.to_s)
      super
    end
  end
end
"##
            .to_vec(),
        ),
        // 16. Shadowed trailing `*args` inside block forwards explicit block argument on `super(*args)`.
        (
            PathBuf::from("app/controllers/trailing_rest_shadow_controller.rb"),
            br##"class TrailingRestShadowController < ActionController::API
  def index
    render plain: "trail:index"
  end

  def show
    render plain: "trail:show"
  end

  private

  def process_action(name, *args)
    [[:show]].each { |args| super(*args) }
  end
end
"##
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let root = scratch::dir("rh_proc_action_regressions");
    let src_dir = root.join("src");
    let out_dir = root.join("out");
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    let (emitted_res, diags) = roundhouse::emit::diagnostics::scope(|| {
        roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby)
    });
    let errors: Vec<_> = diags
        .into_iter()
        .filter(|d| d.severity == roundhouse::diagnostic::Severity::Error)
        .map(|d| d.message)
        .collect();
    assert!(errors.is_empty(), "unexpected emit errors: {errors:?}");
    let emitted = emitted_res.expect("target_files");
    roundhouse::project::write_to_dir(&emitted, &out_dir).expect("write_to_dir");

    // Verify Spinel RBS has no duplicate declarations on DupDefsController or CollideHelperController.
    let spinel_emitted = ruby::emit_spinel(&app);
    for (file_suffix, expected_name) in [
        ("dup_defs_controller.rbs", "def process_action:"),
        ("collide_helper_controller.rbs", "def _roundhouse_process_action:"),
    ] {
        let rbs = spinel_emitted
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with(file_suffix))
            .map(|f| f.content.as_str())
            .unwrap_or_else(|| panic!("missing {file_suffix}"));
        assert_eq!(
            rbs.matches(expected_name).count(),
            1,
            "expected single `{expected_name}` in {file_suffix}:\n{rbs}"
        );
    }

    let script = r##"
require_relative "runtime/action_controller"
require_relative "runtime/action_dispatch_request"
require_relative "app/controllers/application_controller"
require_relative "app/controllers/dup_defs_controller"
require_relative "app/controllers/child_hook_controller"
require_relative "app/controllers/inherit_only_controller"
require_relative "app/controllers/act_name_controller"
require_relative "app/controllers/routed_filter_controller"
require_relative "app/controllers/around_order_controller"
require_relative "app/controllers/routed_filter_var_controller"
require_relative "app/controllers/routed_filter_default_controller"
require_relative "app/controllers/missing_guard_controller"
require_relative "app/controllers/collide_helper_controller"
require_relative "app/controllers/default_super_controller"
require_relative "app/controllers/forward_call_controller"
require_relative "app/controllers/block_shadow_controller"
require_relative "app/controllers/block_shadow_explicit_controller"
require_relative "app/controllers/bare_mut_splat_controller"
require_relative "app/controllers/op_assign_rest_controller"
require_relative "app/controllers/default_act_name_controller"
require_relative "app/controllers/child_attr_collide_controller"
require_relative "app/controllers/block_default_shadow_controller"
require_relative "app/controllers/trailing_rest_shadow_controller"

def run(klass, action)
  c = klass.new
  c.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/" }, {})
  c.params = {}
  c.process_action(action)
  c
end

c = run(DupDefsController, :index)
raise "dup_defs: #{c.response.body.inspect}" unless c.response.body == "second"

c = run(ChildHookController, :index)
raise "child_hook: #{c.response.body.inspect}" unless c.response.body == "child(index)>parent(index)>action(index)"

c = run(InheritOnlyController, :index)
raise "inherit_only: #{c.response.body.inspect}" unless c.response.body == "parent(index)>inherit(index)"

c = run(ActNameController, :index)
raise "act_name body: #{c.response.body.inspect}" unless c.response.body == "index|index"
raise "act_name after: #{c.request.get_header("an.after").inspect}" unless c.request.get_header("an.after") == "index"

c = run(RoutedFilterController, :index)
raise "routed_filter: #{c.response.body.inspect}" unless c.response.body == "auth|"
raise "routed_filter after: #{c.request.get_header("rf.after").inspect}" unless c.request.get_header("rf.after").nil?

c = run(AroundOrderController, :index)
raise "around_order: #{c.response.body.inspect}" unless c.response.body == "around>before>"

c = run(RoutedFilterVarController, :index)
raise "routed_filter_var: #{c.response.body.inspect}" unless c.response.body == "auth|"
c = run(RoutedFilterDefaultController, :index)
raise "routed_filter_default: #{c.response.body.inspect}" unless c.response.body == "auth|"

raised_not_found = false
begin
  run(MissingGuardController, :nope)
rescue AbstractController::ActionNotFound
  raised_not_found = true
end
raise "expected ActionNotFound before hook runs" unless raised_not_found
c = run(MissingGuardController, :index)
raise "valid action without super should stop in hook: #{c.response.status} #{c.response.body.inspect}" unless c.response.status == 200 && c.response.body == "stopped-in-hook"

c = run(CollideHelperController, :index)
raise "collide_helper: #{c.response.body.inspect}" unless c.response.body == "helper:user-helper"

c = run(DefaultSuperController, :index)
raise "default_super: #{c.response.body.inspect}" unless c.response.body == "from-default-super"

c = run(ForwardCallController, :index)
raise "forward_call: #{c.response.body.inspect}" unless c.response.body == "audited:index"

c = run(BlockShadowController, :index)
raise "block_shadow bare: #{c.response.body.inspect}" unless c.response.body == "shadow-bare:index"

c = run(BlockShadowExplicitController, :index)
raise "block_shadow explicit: #{c.response.body.inspect}" unless c.response.body == "shadow-exp:show"

c = run(BareMutSplatController, :index)
raise "bare_mut_splat: #{c.response.body.inspect}" unless c.response.body == "bare-mut:show"

c = run(OpAssignRestController, :index)
raise "op_assign_rest: #{c.response.body.inspect}" unless c.response.body == "marked:no"

c = run(DefaultActNameController, :index)
raise "default_act_name: #{c.response.body.inspect}" unless c.response.body == "index"

c = run(ChildAttrCollideController, :index)
raise "child_attr_collide: #{c.response.body.inspect}" unless c.response.body == "parent(index)>attr-ok"

c = run(BlockDefaultShadowController, :index)
raise "block_default_shadow: #{c.response.body.inspect}" unless c.response.body == "idx:show"

c = run(TrailingRestShadowController, :index)
raise "trailing_rest_shadow: #{c.response.body.inspect}" unless c.response.body == "trail:show"

puts "ALL_REGRESSIONS_OK"
"##;

    let mut cmd = std::process::Command::new("ruby");
    cmd.arg("-e").arg(script).current_dir(&out_dir);
    let Some(out) = prerequisite::output_of(&mut cmd) else {
        return;
    };
    assert!(
        out.status.success(),
        "ruby regressions script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ALL_REGRESSIONS_OK"));
}

#[test]
fn explicit_extra_super_args_between_hooks_reports_unsupported_error() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  get "/extra", to: "extra_child#index"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/extra_parent_controller.rb"),
            br#"class ExtraParentController < ActionController::API
  private

  def process_action(name, marker = "default")
    request.set_header("extra.marker", marker.to_s)
    super(name)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/extra_child_controller.rb"),
            br#"class ExtraChildController < ExtraParentController
  def index
    render plain: request.get_header("extra.marker").to_s
  end

  private

  def process_action(name)
    super(name, "child")
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let root = scratch::dir("rh_proc_action_extra_super");
    let src_dir = root.join("src");
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let (_, diags) = roundhouse::emit::diagnostics::scope(|| {
        let _ = roundhouse::project::target_files(
            &app,
            &src_dir,
            roundhouse::project::BuildTarget::Ruby,
        );
    });
    assert!(
        diags.iter().any(|d| {
            d.severity == roundhouse::diagnostic::Severity::Error
                && d.message.contains("explicit extra arguments")
        }),
        "expected Unsupported error for super(name, \"child\"), got: {diags:#?}"
    );
}

/// Rails runs a public method a hook hands `super` even when no route reaches it; the dispatcher has no arm for it,
/// so the request would answer with nothing. Reported rather than emitted silently broken.
#[test]
fn super_to_an_unrouted_action_reports_unsupported_error() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  get "/only_index", to: "unrouted_super#index"
  get "/child_index", to: "unrouted_child#index"
  get "/default_index", to: "unrouted_default#index"
  get "/first_default", to: "first_default#index"
  get "/chain_leaf", to: "chain_leaf#index"
  get "/no_super_child", to: "no_super_child#index"
  get "/kw_child", to: "kw_child#index"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/unrouted_super_controller.rb"),
            br#"class UnroutedSuperController < ActionController::API
  def index
    render plain: "index"
  end

  def show
    render plain: "show"
  end

  private

  def process_action(name)
    super(:show)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/unrouted_parent_controller.rb"),
            br#"class UnroutedParentController < ActionController::API
  private

  def process_action(name)
    super(:edit)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/unrouted_child_controller.rb"),
            br#"class UnroutedChildController < UnroutedParentController
  def index
    render plain: "index"
  end

  def edit
    render plain: "edit"
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/unrouted_default_controller.rb"),
            br#"class UnroutedDefaultController < ActionController::API
  def index
    render plain: "index"
  end

  def destroy
    render plain: "destroy"
  end

  private

  def process_action(name, result = super(:destroy))
    result
  end
end
"#
            .to_vec(),
        ),
        // Never reported: the first positional's default never runs, and a middle hook's super reaches the hook above.
        (
            PathBuf::from("app/controllers/first_default_controller.rb"),
            br#"class FirstDefaultController < ActionController::API
  def index
    render plain: "index"
  end

  def preview
    render plain: "preview"
  end

  private

  def process_action(name = super(:preview))
    super
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_top_controller.rb"),
            br#"class ChainTopController < ActionController::API
  private

  def process_action(name)
    super(:index)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_middle_controller.rb"),
            br#"class ChainMiddleController < ChainTopController
  private

  def process_action(name)
    super(:archive)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_leaf_controller.rb"),
            br#"class ChainLeafController < ChainMiddleController
  def index
    render plain: "index"
  end

  def archive
    render plain: "archive"
  end
end
"#
            .to_vec(),
        ),
        // A child that overrides the hook without super never reaches its parent's: not reported.
        (
            PathBuf::from("app/controllers/hidden_parent_controller.rb"),
            br#"class HiddenParentController < ActionController::API
  private

  def process_action(name)
    super(:hidden)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/no_super_child_controller.rb"),
            br#"class NoSuperChildController < HiddenParentController
  def index
    render plain: "index"
  end

  private

  def process_action(name)
    render plain: "child"
  end
end
"#
            .to_vec(),
        ),
        // A top hook's keyword default is evaluated with its super: reported.
        (
            PathBuf::from("app/controllers/kw_parent_controller.rb"),
            br#"class KwParentController < ActionController::API
  private

  def process_action(name, result: super(:kwshow))
    result
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/kw_child_controller.rb"),
            br#"class KwChildController < KwParentController
  def index
    render plain: "index"
  end

  def kwshow
    render plain: "kwshow"
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let root = scratch::dir("rh_proc_action_unrouted_super");
    let src_dir = root.join("src");
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }
    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let (_, diags) = roundhouse::emit::diagnostics::scope(|| {
        let _ = roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby);
    });
    assert!(
        diags.iter().any(|d| {
            d.severity == roundhouse::diagnostic::Severity::Error && d.message.contains("`super(:show)` names an action no route reaches")
        }),
        "expected Unsupported error for super(:show), got: {diags:#?}"
    );
    for target in ["edit", "destroy", "kwshow"] {
        assert!(
            diags.iter().any(|d| {
                d.severity == roundhouse::diagnostic::Severity::Error
                    && d.message.contains(&format!("`super(:{target})` names an action no route reaches"))
            }),
            "expected Unsupported error for super(:{target}), got: {diags:#?}"
        );
    }
    for target in ["preview", "archive", "hidden"] {
        assert!(
            !diags.iter().any(|d| d.message.contains(&format!("`super(:{target})`"))),
            "super(:{target}) never reaches the dispatcher, got: {diags:#?}"
        );
    }
}
