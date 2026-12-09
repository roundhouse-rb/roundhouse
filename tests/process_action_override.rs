//! Controllers that define their own `def process_action(...)` hook around
//! `super` (e.g., to override `action_dispatch.parameter_filter` via
//! `request.set_header` before dispatch) must chain into Roundhouse's
//! synthesized dispatcher rather than colliding with it.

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

    let src_dir = std::env::temp_dir().join(format!("rh_proc_action_edge_src_{}", std::process::id()));
    let out_dir = std::env::temp_dir().join(format!("rh_proc_action_edge_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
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

    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(&out_dir)
        .output()
        .expect("run ruby");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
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

    let src_dir = std::env::temp_dir().join(format!("rh_proc_action_src_{}", std::process::id()));
    let out_dir = std::env::temp_dir().join(format!("rh_proc_action_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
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
raise "delete_header failed" unless req.delete_header("custom.seen") == "yes"
raise "header still present" unless req.get_header("custom.seen").nil?
puts "PROCESS_ACTION_OVERRIDE_OK"
"##;

    let out = std::process::Command::new("ruby")
        .arg("-e")
        .arg(script)
        .current_dir(&out_dir)
        .output()
        .expect("run ruby");
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
    assert!(
        out.status.success(),
        "ruby script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PROCESS_ACTION_OVERRIDE_OK"));
}
