//! Edge shapes of `respond_to` / implicit render negotiation, replayed
//! against actionpack 8.1.3.1 + turbo-rails 2.0.23. `expected.json` is what
//! `tests/support/respond_to_edges/oracle.rb` printed for the SAME controllers
//! (`ruby oracle.rb > expected.json`); shapes the lowering refuses live in
//! `refused_probes_controller.rb`, and the tests for them assert the
//! compile-time error rather than a response.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use roundhouse::project::BuildTarget;

const PROBES: &str = include_str!("support/respond_to_edges/probes_controller.rb");
const REFUSED: &str = include_str!("support/respond_to_edges/refused_probes_controller.rb");
const EXPECTED: &str = include_str!("support/respond_to_edges/expected.json");
const ACCEPTS: &str = include_str!("support/respond_to_edges/accepts.rb");

const VIEWS: &[&str] = &[
    "probes/any_bare.turbo_stream.erb",
    "probes/h_bare_noview.turbo_stream.erb", "probes/h_cond.html.erb", "probes/h_cond.turbo_stream.erb",
    "probes/h_multi.html.erb", "probes/h_multi.turbo_stream.erb", "probes/h_other.html.erb",
    "probes/h_other_alt.html.erb", "probes/h_redirect.turbo_stream.erb", "probes/h_side.html.erb",
    "probes/h_side.turbo_stream.erb", "probes/h_side_json.html.erb", "probes/h_side_json.turbo_stream.erb",
    "probes/mixed.turbo_stream.erb", "probes/other.html.erb",
    "probes/force_plain.html.erb", "probes/force_plain.turbo_stream.erb",
    "probes/force_turbo.html.erb", "probes/force_turbo.turbo_stream.erb",
    "refused_probes/helper_resp.html.erb", "refused_probes/helper_resp.turbo_stream.erb",
];

fn view(rel: &str) -> String {
    let p = format!("{}/tests/support/respond_to_edges/views/{rel}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(p).expect("view")
}

const ROUTES: &[(&str, &str)] = &[
    ("h_side", "probes"), ("h_side_json", "probes"), ("h_multi", "probes"), ("h_other", "probes"),
    ("h_redirect", "probes"), ("h_bare_noview", "probes"), ("any_bare", "probes"),
    ("mixed", "probes"), ("pin", "probes"), ("semi", "probes"), ("h_cond", "probes"),
    ("any_multi", "probes"), ("cond_arm", "probes"),
    ("force_json", "probes"), ("force_turbo", "probes"), ("force_plain", "probes"),
];

const REFUSED_ROUTES: &[(&str, &str)] = &[
    ("force_param", "refused_probes"), ("helper_resp", "refused_probes"),
    ("assign_param", "refused_probes"),
];

fn probes_overlay(file: &str, controller: &str, routes: &[(&str, &str)]) -> emit_and_run::Overlay {
    let mut r = String::from("  root \"articles#index\"\n");
    for (a, c) in routes {
        r.push_str(&format!("  match \"probes/{a}(.:format)\" => \"{c}#{a}\", via: [:get, :post]\n"));
    }
    let mut o = emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &r)
        .write(&format!("app/controllers/{file}"), controller);
    // Only this controller's own views: the other controller's templates read ivars nothing here sets.
    let dir = format!("{}/", file.trim_end_matches("_controller.rb"));
    for v in VIEWS.iter().filter(|v| v.starts_with(&dir)) {
        o = o.write(&format!("app/views/{v}"), &view(v));
    }
    o
}

const REPLAY: &str = r##"
require "json"
require "stringio"
expected = JSON.parse(DATA_EXPECTED)
only = ONLY_NAMES
failures = []
expected.each do |row|
  next if only && !only.include?(row["name"])
  path, qs = row["path"].split("?", 2)
  env = { "REQUEST_METHOD" => "POST", "PATH_INFO" => path, "QUERY_STRING" => qs.to_s }.merge(row["env"] || {})
  label = row["accept_label"]
  env["HTTP_ACCEPT"] = ALL.fetch(label) if label
  out = StringIO.new
  got = begin
    Main.run(env, StringIO.new(""), out)
    head, body = out.string.split("\r\n\r\n", 2)
    { "status" => head[/^Status: (\d+)/, 1].to_i,
      "content_type" => head[/^Content-Type: (.*?)\r?$/i, 1],
      "body" => body.to_s }
  rescue Exception => e
    { "status" => -1, "content_type" => nil, "body" => "RAISED #{e.class}: #{e.message[0, 80]}" }
  end
  want = { "status" => row["status"], "content_type" => row["content_type"], "body" => row["body"] }
  norm = ->(h) { h.merge("content_type" => h["content_type"].to_s.downcase.delete(" ")) }
  failures << "DIFF #{row["name"]}\n  rails: #{want.inspect[0, 220]}\n  ours : #{got.inspect[0, 220]}" unless norm.(got) == norm.(want)
end
puts failures.join("\n")
puts "replayed #{expected.length}, #{failures.length} differ"
"##;

/// Replay only the named rows; the test fails when the emitted app answers
/// any of them differently from Rails (or emit reports errors).
fn replay(names: &[&str]) {
    let only = format!("ONLY_NAMES = {:?}\n", names);
    let script = format!(
        "{}\n{}DATA_EXPECTED = <<~'EXPECTED_JSON'\n{}\nEXPECTED_JSON\n{}",
        ACCEPTS, only, EXPECTED, REPLAY
    );
    let run = probes_overlay("probes_controller.rb", PROBES, ROUTES).run_ruby(&script);
    eprintln!("emit errors: {:?}", run.errors);
    run.assert_passes();
    assert!(run.stdout.contains(", 0 differ"), "differs from Rails:\n{}", run.stdout);
}

/// `format.html { side effects only }` then the implicit render: Rails pins the
/// lookup to the arm's format (html), so a Turbo Accept still gets html.
#[test]
fn html_block_with_side_effects_renders_html_for_a_turbo_accept() {
    replay(&["h_side turbo", "h_side_json turbo", "h_side ws", "h_side upper_turbo", "h_side q0_html"]);
}

/// A bare `format.html` with only a turbo_stream template: Rails answers 406.
#[test]
fn bare_html_arm_with_no_html_template_is_unknown_format() {
    replay(&["h_bare_noview turbo", "h_bare_noview star", "h_bare_noview html_turbo", "h_bare_noview html"]);
}

/// 33+ items: Rails still finds the html item after them.
#[test]
fn accept_item_bound_does_not_change_the_outcome() {
    replay(&["h_multi late_html", "h_multi late_html_q", "h_multi empties_then_html"]);
}

/// `text/*` / `application/*` wildcards and Rails' case-sensitive lookup.
#[test]
fn accept_type_wildcards_and_case() {
    replay(&["h_multi text_star", "h_multi app_star", "h_multi upper"]);
}

/// `?format=json` is `params[:format]`, which beats Accept in Rails.
#[test]
fn query_string_format_pins_the_arm() {
    replay(&["pin ?format=json", "pin ?format=turbo_stream", "h_side_json ?format=json"]);
}

/// The emit errors for the refused shapes (`REFUSED`), each of which the
/// lowering cannot run and so must report rather than emit verbatim.
fn refused_errors() -> Vec<String> {
    let (_emitted, errors) = probes_overlay("refused_probes_controller.rb", REFUSED, REFUSED_ROUTES)
        .emit(BuildTarget::Ruby);
    errors
}

/// `request.format = :json` is the format a later `respond_to` chooses by, and not the implicit render's
/// (`force_plain`), whose formats Rails read before the action ran.
#[test]
fn a_format_the_action_sets_is_the_later_respond_tos() {
    let labels = ["html", "turbo", "json", "star", "none", "html_turbo", "png", "browser"];
    let names: Vec<String> =
        ["force_json", "force_turbo", "force_plain"].iter().flat_map(|a| labels.iter().map(move |l| format!("{a} {l}"))).collect();
    replay(&names.iter().map(String::as_str).collect::<Vec<_>>());
}

/// A value the source does not name may be a String, a `Mime::Type` or nil.
#[test]
fn a_format_only_the_run_knows_is_an_error() {
    let errors = refused_errors();
    let n = errors.iter().filter(|e| e.contains("request.format = ")).count();
    assert_eq!(n, 1, "force_param: {errors:?}");
}

/// `format.json { } if params[:j]`: the json arm exists only on the
/// requests that registered it, so without `j` a json request is 406.
#[test]
fn a_conditionally_registered_arm_answers_only_where_it_registered() {
    replay(&[
        "cond_arm json", "cond_arm html", "cond_arm turbo", "cond_arm j json", "cond_arm j html",
        "cond_arm j turbo", "cond_arm star", "cond_arm none", "cond_arm html_turbo", "cond_arm png", "cond_arm browser",
    ]);
}

/// `format.any(:json, :turbo_stream) { }` registers each named format with
/// the block, beside the html arm; png is none of them (406).
#[test]
fn format_any_with_a_mime_list_answers_each_named_format() {
    replay(&[
        "any_multi html", "any_multi turbo", "any_multi json", "any_multi star", "any_multi none",
        "any_multi html_turbo", "any_multi png", "any_multi browser",
    ]);
}

/// A bare `format.turbo_stream` in a private helper has no action whose
/// template it could render.
#[test]
fn respond_to_with_bare_arms_in_a_private_helper_is_an_error() {
    let errors = refused_errors();
    assert!(
        errors.iter().any(|e| e.contains("format.turbo_stream") && e.contains("not in a public action body")),
        "{errors:?}"
    );
}

/// Renaming the block parameter to `format` is unsound when the block
/// writes to the parameter: the write would land on the action's own
/// `format` local. (Reading such a local is fine: `shadow_local`.)
#[test]
fn a_write_to_a_renamed_block_parameter_is_an_error() {
    let errors = refused_errors();
    assert!(errors.iter().any(|e| e.contains("assigns to its own parameter")), "{errors:?}");
}

/// Sanity: shapes that SHOULD already agree (control group).
#[test]
fn control_group_agrees() {
    replay(&["h_other turbo", "h_other json", "h_multi turbo", "h_multi json", "h_cond turbo", "mixed turbo",
             "mixed html", "any_bare turbo", "h_side html", "h_side json", "h_multi ws", "h_multi badq",
             "h_multi dupq", "h_multi spq", "h_multi negq", "h_multi expq", "h_multi long_item", "h_multi params"]);
}
