//! `respond_to` arms registered from inside other code: a transaction's
//! block, a `rescue`, a loop, a modifier `if`, an `if` beside direct arms.
//!
//! Rails runs the `respond_to` block to its end, recording each
//! `format.<x>` it reaches (a format's first registration wins), and only
//! then negotiates and runs one arm. The lowering used to refuse every such
//! arm, since the static flattening cannot tell which arms a path
//! registers.
//!
//! The expected table is MEASURED: `tests/support/respond_to_nested/
//! oracle.rb` runs the same probe controller under actionpack 8.1 against
//! seven Accept headers and a pinned format, and `expected.json` is what it
//! printed.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[path = "support/respond_to_nested.rs"]
mod contract;

use contract::{routes_for, EXPECTED};
use roundhouse::project::BuildTarget;

fn probes() -> emit_and_run::Overlay {
    contract::overlay()
}

const REPLAY: &str = r##"
require "json"
require "stringio"
expected = JSON.parse(DATA_EXPECTED)
failures = []
expected.each do |row|
  path, qs = row["path"].split("?", 2)
  env = { "REQUEST_METHOD" => "POST", "PATH_INFO" => path, "QUERY_STRING" => qs.to_s }
  env["HTTP_ACCEPT"] = row["accept"] unless row["accept"].nil?
  out = StringIO.new
  Main.run(env, StringIO.new(""), out)
  head, body = out.string.split("\r\n\r\n", 2)
  got = {
    "status" => head[/^Status: (\d+)/, 1].to_i,
    "content_type" => head[/^Content-Type: (.*?)\r?$/i, 1],
    "body" => body.to_s,
  }
  want = { "status" => row["status"], "content_type" => row["content_type"], "body" => row["body"] }
  # Header case and spacing are not behavior: `charset=UTF-8` vs `utf-8`.
  norm = ->(h) { h.merge("content_type" => h["content_type"].to_s.downcase.delete(" ")) }
  failures << "#{row["name"]} (Accept: #{row["accept"].inspect})\n  rails: #{want.inspect}\n  ours : #{got.inspect}" unless norm.(got) == norm.(want)
end
raise "#{failures.length} of #{expected.length} responses differ from Rails:\n" + failures.join("\n") unless failures.empty?
puts "replayed #{expected.length} responses"
"##;

fn replay_script() -> String {
    format!("DATA_EXPECTED = <<~'EXPECTED_JSON'\n{EXPECTED}\nEXPECTED_JSON\n{REPLAY}")
}

#[test]
fn every_probe_answers_what_rails_answers_for_every_accept() {
    let run = probes().run_ruby(&replay_script());
    run.assert_passes();
    assert!(run.stdout.contains("replayed 80 responses"), "stdout: {}", run.stdout);
}

#[test]
fn the_spinel_tree_lowers_the_same_controller_without_errors() {
    let (_emitted, errors) = probes().emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "spinel tree reports errors:\n{}", errors.join("\n"));
}

#[test]
fn an_arm_reading_its_blocks_own_local_is_an_error() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [1].each do |i|
        format.html { render html: "row #{i}" }
      end
    end
  end
end
"#;
    let (_emitted, errors) = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(&["probe"]))
        .write("app/controllers/probes_controller.rb", controller)
        .emit(BuildTarget::Ruby);
    assert!(
        errors.iter().any(|e| e.contains("reads a local of the block it is registered in")),
        "{}",
        errors.join("\n")
    );
}

fn probe_errors(controller: &str, target: BuildTarget) -> (emit_and_run::Emitted, Vec<String>) {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(&["probe"]))
        .write("app/controllers/probes_controller.rb", controller)
        .emit(target)
}

#[test]
fn an_arm_reading_a_parallel_assignments_local_is_an_error() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [1].each do |_i|
        label, _unused = ["ok", 0]
        format.html { render html: label }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(controller, BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("reads a local of the block it is registered in")), "{}", errors.join("\n"));
}

/// An inner `respond_to` negotiates its own arms; absorbed into the outer log, it would raise UnknownFormat first.
#[test]
fn a_respond_to_nested_in_logged_arms_is_an_error() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [1].each do |_i|
        format.json { render json: { a: 1 } }
      end
      respond_to do |inner|
        inner.html { render html: "inner" }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(controller, BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("nested respond_to") || e.contains("each negotiates its own arms")), "{}", errors.join("\n"));
}

/// On the Spinel tree a json arm it cannot encode answers with the html arm, and that is the html site that
/// registered, not the first in the source.
#[test]
fn a_json_fallback_runs_the_registered_html_arm() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      if params[:a]
        format.html { render html: "A" }
      else
        format.html { render html: "B" }
      end
      format.json { render json: JSON.parse("{}") }
    end
  end
end
"#;
    let (emitted, errors) = probe_errors(controller, BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let src = std::fs::read_to_string(emitted.join("app/controllers/probes_controller.rb")).expect("controller");
    assert!(src.contains(r#"registered_site(__rh_respond_arms, ["html", "html", "json"], "html")"#), "{src}");
}

/// A block parameter's default reads the iterator's `i` before a later parameter of the same name shadows it.
#[test]
fn an_arm_whose_block_default_reads_the_iterators_local_is_an_error() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [7].each do |i|
        format.html { render html: [[]].map { |x = i, i = 0| x.to_s }.join }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(controller, BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("reads a local of the block it is registered in")), "{}", errors.join("\n"));
}

/// A `rescue_from` block's own local stays its value when the transaction block in its `respond_to` leaves it alone.
#[test]
fn a_rescue_handlers_local_is_not_reset_by_a_transaction_block() {
    let controller = r#"class ProbesController < ApplicationController
  skip_forgery_protection
  rescue_from ArgumentError do |_error|
    note = "before"
    respond_to do |format|
      Article.transaction do
        note = "changed" if params[:change]
        format.html { render html: note }
      end
    end
  end

  def probe
    raise ArgumentError, "boom"
  end
end
"#;
    let run = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(&["probe"]))
        .write("app/controllers/probes_controller.rb", controller)
        .run_ruby(
            r##"require "stringio"
bodies = ["", "change=1"].map do |qs|
  out = StringIO.new
  Main.run({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/probes/probe", "QUERY_STRING" => qs, "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), out)
  out.string.split("\r\n\r\n", 2)[1]
end
raise "bodies: #{bodies.inspect}" unless bodies == ["before", "changed"]
puts "handler passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("handler passed"), "{}", run.stdout);
}

/// A name the action assigns only after its `respond_to` is no action local yet: the transaction's write is hoisted.
#[test]
fn a_local_assigned_after_the_respond_to_still_hoists() {
    let controller = r#"class ProbesController < ApplicationController
  skip_forgery_protection

  def probe
    respond_to do |format|
      Article.transaction do
        note = "inside"
        format.html { render html: note }
      end
    end
    note = "after"
  end
end
"#;
    let run = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(&["probe"]))
        .write("app/controllers/probes_controller.rb", controller)
        .run_ruby(
            r##"require "stringio"
out = StringIO.new
Main.run({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/probes/probe", "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), out)
body = out.string.split("\r\n\r\n", 2)[1]
raise "body: #{body.inspect}" unless body == "inside"
puts "after passed"
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("after passed"), "{}", run.stdout);
}

/// Two transaction blocks assigning one name each hold their own local; joined into one, the arm would read the
/// second block's value, so an arm reading it is refused.
#[test]
fn a_name_two_transaction_blocks_assign_is_not_joined() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      Article.transaction do
        note = "first"
        format.html { render html: note }
      end
      Article.transaction do
        note = "second"
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(controller, BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("reads a local of the block it is registered in")), "{}", errors.join("\n"));
}

/// A keyword default sees the nested block's own `*rest`, declared before it, not the iterator's binding.
#[test]
fn a_keyword_default_reading_the_blocks_own_rest_is_lowered() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [7].each do |i|
        format.html { render html: [[1]].map { |*i, x: i| x.to_s }.join }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(controller, BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("reads a local of the block it is registered in")), "{}", errors.join("\n"));
}

fn probe_body(action_body: &str) -> String {
    let controller = format!(
        "class ProbesController < ApplicationController\n  skip_forgery_protection\n\n  def probe\n{action_body}  end\nend\n"
    );
    let run = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &routes_for(&["probe"]))
        .write("app/controllers/probes_controller.rb", &controller)
        .run_ruby(
            r##"require "stringio"
out = StringIO.new
Main.run({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/probes/probe", "HTTP_ACCEPT" => "text/html" }, StringIO.new(""), out)
puts "BODY=" + out.string.split("\r\n\r\n", 2)[1].to_s
"##,
        );
    run.assert_passes();
    run.stdout.lines().find_map(|l| l.strip_prefix("BODY=")).unwrap_or_default().to_string()
}

/// What Ruby binds where the transaction's arm reads `note`, in the shapes that decide whether it is hoisted.
#[test]
fn transaction_locals_follow_rubys_scoping() {
    // A condition's assignment binds the action's `note` before the branch runs.
    assert_eq!(
        probe_body("    if (note = \"before\")\n      respond_to do |format|\n        Article.transaction do\n          note = \"changed\" if params[:change]\n          format.html { render html: note }\n        end\n      end\n    end\n"),
        "before"
    );
    // An earlier iterator's `note` is its own; the transaction's is hoisted.
    assert_eq!(
        probe_body("    [1].each { note = \"iterator\"; nil }\n    respond_to do |format|\n      Article.transaction do\n        note = \"inside\"\n        format.html { render html: note }\n      end\n    end\n"),
        "inside"
    );
    // One transaction assigning a name twice is no sibling.
    assert_eq!(
        probe_body("    respond_to do |format|\n      Article.transaction do\n        note = \"first\"\n        spare = 0\n        note = \"last\"\n        format.html { render html: note + spare.to_s }\n      end\n    end\n"),
        "last0"
    );
}

/// A `next` the arm's own block owns has no block to leave once the arm runs after the `respond_to` block; one a
/// nested iterator owns stays.
#[test]
fn an_arm_leaving_its_own_block_with_next_is_an_error() {
    let refused = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [1].each do
        format.html { render html: "ok"; next }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(refused, BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("next`/`break")), "{}", errors.join("\n"));
    let kept = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      [1].each do
        format.html { render html: [1, 2].map { |n| next n * 2 }.join }
      end
    end
  end
end
"#;
    let (_, errors) = probe_errors(kept, BuildTarget::Ruby);
    assert!(!errors.iter().any(|e| e.contains("next`/`break")), "{}", errors.join("\n"));
}

/// Without an html arm, a json arm the Spinel tree cannot encode falls back to the registered `format.any`.
#[test]
fn a_json_fallback_without_an_html_arm_runs_the_registered_any() {
    let controller = r#"class ProbesController < ApplicationController
  def probe
    respond_to do |format|
      format.any { render html: "fallback" }
      format.json { render json: JSON.parse("{}") } if params[:j]
    end
  end
end
"#;
    let (emitted, errors) = probe_errors(controller, BuildTarget::Spinel);
    assert!(errors.is_empty(), "{}", errors.join("\n"));
    let src = std::fs::read_to_string(emitted.join("app/controllers/probes_controller.rb")).expect("controller");
    assert!(src.contains(r#"registered_site(__rh_respond_arms, ["any", "json"], "any")"#), "{src}");
}
