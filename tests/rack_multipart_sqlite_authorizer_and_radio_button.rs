//! Tests for:
//! 1. `Rack::BadRequest` and `Rack::Multipart::*` exception constants & runtime hierarchy.
//! 2. `SQLite3::AuthorizationException` and `SQLite3::Database#authorizer=`.
//! 3. `radio_button_tag` view helper lowering (inline HTML, no runtime helper dispatch).

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::analyze::{diagnose, Analyzer};
use roundhouse::diagnostic::Severity;
use roundhouse::project::BuildTarget;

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
fn rack_multipart_errors_and_sqlite3_authorizer_check_and_emit_cleanly() {
    let files = [
        (
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n",
        ),
        (
            "config/routes.rb",
            r##"
Rails.application.routes.draw do
  get "/check", to: "checks#show"
end
"##,
        ),
        (
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        ),
        (
            "app/services/multipart_guard.rb",
            r##"
class MultipartGuard
  REASONS = {
    Rack::Multipart::BoundaryTooLongError => "boundary",
    Rack::Multipart::MultipartPartLimitError => "too_many_parts",
    Rack::Multipart::MultipartTotalPartLimitError => "too_many_parts"
  }.freeze

  def self.classify
    begin
      "ok"
    rescue Rack::BadRequest => error
      REASONS.find { |klass, _| error.is_a?(klass) }&.last || "invalid_fields"
    end
  end
end
"##,
        ),
        (
            "app/services/ro_database.rb",
            r##"
class RoDatabase
  ALLOWED = [19, 20, 21, 31, 33].freeze

  def self.run(path, sql)
    db = SQLite3::Database.new(path)
    begin
      db.authorizer = ->(action, *) { ALLOWED.include?(action) ? 0 : 1 }
      db.execute(sql)
      "ok"
    rescue SQLite3::AuthorizationException
      "denied"
    ensure
      db.close
    end
  end
end
"##,
        ),
        (
            "app/controllers/checks_controller.rb",
            r##"
class ChecksController < ApplicationController
  def show
    @chosen = params[:chosen].to_s
    @chosen = "app" if @chosen.empty?
    @replacing = params[:replacing].to_s != "0"
    _guard = MultipartGuard.classify
    _db = RoDatabase.run(":memory:", "SELECT 1")
  end
end
"##,
        ),
        (
            "app/views/checks/show.html.erb",
            r##"
<div class="modes">
  <label><%= radio_button_tag :github_mode, "app", @chosen == "app", id: "github_mode_app_#{@replacing ? "swap" : "new"}" %> App</label>
  <label><%= radio_button_tag :color, "blue", false, class: "pick" %> Blue</label>
</div>
"##,
        ),
    ];

    let mut app = app_from_files(&files);

    assert_eq!(
        error_messages(&app),
        Vec::<String>::new(),
        "expected Rack::BadRequest, Rack::Multipart::*, SQLite3::AuthorizationException, and radio_button_tag to check with zero errors"
    );

    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    let rendered = view_lcs
        .iter()
        .map(|lc| format!("{lc:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("<input type=\\\"radio\\\" name=\\\"github_mode\\\"")
            || rendered.contains("<input type=\"radio\" name=\"github_mode\""),
        "expected radio_button_tag to inline <input type=\"radio\">: {rendered}"
    );
    assert!(
        rendered.contains("color_blue"),
        "expected default radio_button_tag id to sanitize name_value: {rendered}"
    );
    assert!(
        !rendered.contains("radio_button_tag"),
        "expected radio_button_tag not to survive lowering: {rendered}"
    );

    let overlay = files
        .iter()
        .fold(emit_and_run::empty_app(), |o, (path, content)| o.write(path, content));
    overlay
        .run_ruby(
            r##"
require "stringio"

status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/check",
  "QUERY_STRING" => "",
  "rack.input" => StringIO.new("")
)
html = body.join
raise "expected 200, got #{status}: #{html.inspect}" unless status == 200

checked_input = '<input type="radio" name="github_mode" id="github_mode_app_swap" value="app" checked="checked">'
unchecked_input = '<input type="radio" name="color" id="color_blue" value="blue" class="pick">'
raise "missing checked github_mode input:\n#{html}" unless html.include?(checked_input)
raise "missing unchecked color input:\n#{html}" unless html.include?(unchecked_input)
raise "expected exactly one checked input:\n#{html}" unless html.scan('checked="checked"').length == 1

status2, _headers2, body2 = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/check",
  "QUERY_STRING" => "chosen=other&replacing=0",
  "rack.input" => StringIO.new("")
)
html2 = body2.join
raise "expected 200 on unchecked branch, got #{status2}: #{html2.inspect}" unless status2 == 200

unchecked_github = '<input type="radio" name="github_mode" id="github_mode_app_new" value="app">'
raise "missing unchecked github_mode input with new id:\n#{html2}" unless html2.include?(unchecked_github)
raise "missing unchecked color input on second request:\n#{html2}" unless html2.include?(unchecked_input)
raise "expected zero checked inputs on second request:\n#{html2}" if html2.include?('checked="checked"')
"##,
        )
        .assert_passes();
}

#[test]
fn rack_multipart_rbs_and_ancestry_match_rack_3() {
    let rbs = std::fs::read_to_string("runtime/ruby/rack_utils.rbs").expect("read rack_utils.rbs");
    ruby_rbs::node::parse(&rbs).expect("rack_utils.rbs must parse as valid RBS");

    let app = app_from_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw { get '/x', to: 'x#show' }\n",
        ),
        (
            "app/controllers/x_controller.rb",
            r##"
class XController < ApplicationController
  def show
    _a = begin
      raise Rack::Multipart::Error, "x"
    rescue Rack::Multipart::BoundaryTooLongError => e
      e.message
    end
    _b = begin
      raise Rack::Multipart::MultipartPartLimitError, "y"
    rescue Errno::EMFILE => e
      e.message
    end
  end
end
"##,
        ),
    ]);
    assert_eq!(error_messages(&app), Vec::<String>::new());
}

#[test]
fn radio_button_tag_evaluates_dynamic_args_once_and_applies_option_overrides() {
    let mut app = app_from_files(&[
        (
            "config/routes.rb",
            "Rails.application.routes.draw { get '/radios', to: 'radios#show' }\n",
        ),
        (
            "app/controllers/radios_controller.rb",
            r##"
class RadiosController < ApplicationController
  def show
    @names = ["color", "size"]
    @values = ["blue", "red"]
  end
end
"##,
        ),
        (
            "app/views/radios/show.html.erb",
            r##"
<%= radio_button_tag :color, @values.shift %>
<%= radio_button_tag @names.shift, @values.shift %>
<%= radio_button_tag :color, "blue", value: "red", name: "shade", type: "hidden", id: "pick_red" %>
"##,
        ),
    ]);

    assert_eq!(error_messages(&app), Vec::<String>::new());
    roundhouse::session::analyze_and_lower_for(&mut app, BuildTarget::Spinel);
    let view_lcs = roundhouse::lower::lower_views_to_library_classes(&app.views, &app, Vec::new());
    let rendered = view_lcs
        .iter()
        .map(|lc| format!("{lc:?}"))
        .collect::<Vec<_>>()
        .join("\n");

    // 1st radio evaluates @values.shift once; 2nd radio evaluates @names.shift
    // once and @values.shift once => total 3 `method: Symbol("shift")` occurrences,
    // never duplicated between id= and name=/value=.
    let shift_count = rendered.matches("method: Symbol(\"shift\")").count();
    assert_eq!(
        shift_count, 3,
        "expected each dynamic radio_button_tag argument to be evaluated exactly once (3 shifts total), got {shift_count}:\n{rendered}"
    );
    assert!(
        rendered.contains("rh_radio_name") && rendered.contains("rh_radio_value"),
        "expected dynamic radio_button_tag args to bind once to local temps:\n{rendered}"
    );

    // Option overrides replace defaults in place (no duplicate type/name/id/value attrs).
    assert!(
        rendered.contains("type=\\\"hidden\\\" name=\\\"shade\\\" id=\\\"pick_red\\\" value=\\\"red\\\"")
            || rendered.contains("type=\"hidden\" name=\"shade\" id=\"pick_red\" value=\"red\""),
        "expected type/name/id/value overrides to replace defaults in place:\n{rendered}"
    );
    assert!(
        !rendered.contains("value=\\\"blue\\\"") && !rendered.contains("value=\"blue\""),
        "expected overridden default value=\"blue\" not to be emitted:\n{rendered}"
    );
    assert!(
        !rendered.contains("color_blue"),
        "expected overridden default id=\"color_blue\" not to be emitted:\n{rendered}"
    );
}

#[test]
fn radio_button_tag_edge_cases_runtime_and_app_helper_override() {
    let ov = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/radios_edge\", to: \"radios_edge#show\"\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/radios_edge_controller.rb",
            r##"
class RadiosEdgeController < ApplicationController
  def show
    @dyn_nil = nil
    @dyn_empty = ""
    @emoji = "🍎"
    @amt = 1.0
    @sym_false = :false
    @sym_upper_false = :FALSE
  end
end
"##,
        )
        .write(
            "app/models/choices.rb",
            r##"
class Choices
  def self.options?
    { id: "from_qmark" }
  end

  def self.checked?
    true
  end
end
"##,
        )
        .write(
            "app/views/radios_edge/show.html.erb",
            r##"
<% attrs = { id: "custom", disabled: true } %>
A:<%= radio_button_tag :color, "blue", attrs %>
B:<%= radio_button_tag :color, "blue", false, attrs %>
C:<%= radio_button_tag :color, "blue", { "disabled" => true, "class" => "pick" } %>
<% group = "color"; rh_radio_name = "blue" %>
D:<%= radio_button_tag group, rh_radio_name %>|LOCAL:<%= rh_radio_name %>
<% items = ["blue", "red"] %>
E:<%= radio_button_tag :color, "base", items.shift == "blue", value: items.shift %>
<% items2 = ["taken"] %>
F:<%= radio_button_tag :color, "base", true, checked: items2.shift %>|LEFT:<%= items2.length %>
G:<%= radio_button_tag :color, nil %>
H:<%= radio_button_tag :color, "" %>
I:<%= radio_button_tag :color, @dyn_nil %>
J:<%= radio_button_tag :color, @dyn_empty %>
K:<%= radio_button_tag :color, "blue", { id: "custom" }, nil %>
L:<%= radio_button_tag @dyn_nil, "blue" %>
M:<%= radio_button_tag @dyn_empty, "blue" %>
N:<%= radio_button_tag @dyn_nil, "blue", attrs %>
<% str_false_opts = { checked: "false" } %>
O:<%= radio_button_tag :color, "blue", str_false_opts %>
P:<%= radio_button_tag :color, "🍎" %>|<%= radio_button_tag :color, @emoji %>
Q:<%= radio_button_tag :color, "blue", Choices.options? %>|<%= radio_button_tag :color, "blue", Choices.checked? %>
R:<%= radio_button_tag :amount, 1.0 %>|<%= radio_button_tag :amount, @amt %>
S:<%= radio_button_tag :color, "blue", { :disabled => true, "disabled" => false } %>
<% sym_false_opts = { checked: :false } %>
T:<%= radio_button_tag :color, "blue", :false %>|<%= radio_button_tag :color, "blue", @sym_false %>|<%= radio_button_tag :color, "blue", @sym_upper_false %>|<%= radio_button_tag :color, "blue", sym_false_opts %>
<% weird_opts = { " " => "v", "x\"y" => "v" } %>
U:<%= radio_button_tag :color, "blue", { " " => "v", "x\"y" => "v" } %>|<%= radio_button_tag :color, "blue", weird_opts %>|<%= radio_button_tag :color, "blue", data: { "x\"y" => "v" } %>|<%= radio_button_tag :color, "blue", { class: ["a", "b"], "x y" => "v", " " => "drop" } %>
<% n = 1; s = "blue" %>
V:<%= radio_button_tag :a, n %>|<%= radio_button_tag :b, s %>
"##,
        );

    ov.run_ruby(
        r##"
require "stringio"
status, _h, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/radios_edge",
  "QUERY_STRING" => "",
  "rack.input" => StringIO.new("")
)
html = body.join
raise "expected 200, got #{status}: #{html.inspect}" unless status == 200

a = html[/^A:(.*)/, 1]
raise "3-arg local Hash attrs failed: #{a.inspect}" unless a == '<input type="radio" name="color" id="custom" value="blue" disabled="disabled">'

b = html[/^B:(.*)/, 1]
raise "4-arg local Hash attrs failed: #{b.inspect}" unless b == '<input type="radio" name="color" id="custom" value="blue" disabled="disabled">'

c = html[/^C:(.*)/, 1]
raise "string-keyed HTML opts failed: #{c.inspect}" unless c == '<input type="radio" name="color" id="color_blue" value="blue" disabled="disabled" class="pick">'

d = html[/^D:(.*)/, 1]
raise "temp collision overwrote local: #{d.inspect}" unless d == '<input type="radio" name="color" id="color_blue" value="blue">|LOCAL:blue'

e = html[/^E:(.*)/, 1]
raise "source-order eval failed: #{e.inspect}" unless e == '<input type="radio" name="color" id="color_base" value="red" checked="checked">'

f = html[/^F:(.*)/, 1]
raise "checked option was skipped on truthy positional checked: #{f.inspect}" unless f == '<input type="radio" name="color" id="color_base" value="base" checked="checked">|LEFT:0'

g = html[/^G:(.*)/, 1]
raise "literal nil value must omit value attr: #{g.inspect}" unless g == '<input type="radio" name="color" id="color_">'

h = html[/^H:(.*)/, 1]
raise "literal empty string value must keep value=\"\": #{h.inspect}" unless h == '<input type="radio" name="color" id="color_" value="">'

i = html[/^I:(.*)/, 1]
raise "dynamic nil value must omit value attr: #{i.inspect}" unless i == '<input type="radio" name="color" id="color_">'

j = html[/^J:(.*)/, 1]
raise "dynamic empty string value must keep value=\"\": #{j.inspect}" unless j == '<input type="radio" name="color" id="color_" value="">'

k = html[/^K:(.*)/, 1]
raise "4-arg explicit nil must treat 3rd Hash arg as truthy checked: #{k.inspect}" unless k == '<input type="radio" name="color" id="color_blue" value="blue" checked="checked">'

l = html[/^L:(.*)/, 1]
raise "dynamic nil name must omit name attr: #{l.inspect}" unless l == '<input type="radio" id="_blue" value="blue">'

m = html[/^M:(.*)/, 1]
raise "dynamic empty name must keep name=\"\": #{m.inspect}" unless m == '<input type="radio" name="" id="_blue" value="blue">'

n = html[/^N:(.*)/, 1]
raise "fallback nil name must omit name attr: #{n.inspect}" unless n == '<input type="radio" id="custom" value="blue" disabled="disabled">'

o = html[/^O:(.*)/, 1]
raise "fallback checked: \"false\" must remain truthy: #{o.inspect}" unless o == '<input type="radio" name="color" id="color_blue" value="blue" checked="checked">'

p = html[/^P:(.*)/, 1]
raise "literal and dynamic supplementary emoji IDs must match: #{p.inspect}" unless p == '<input type="radio" name="color" id="color__" value="🍎">|<input type="radio" name="color" id="color__" value="🍎">'

q = html[/^Q:(.*)/, 1]
raise "?-suffixed method returning Hash vs bool must dispatch at runtime: #{q.inspect}" unless q == '<input type="radio" name="color" id="from_qmark" value="blue">|<input type="radio" name="color" id="color_blue" value="blue" checked="checked">'

r = html[/^R:(.*)/, 1]
raise "literal and dynamic 1.0 float values must match Ruby text: #{r.inspect}" unless r == '<input type="radio" name="amount" id="amount_1.0" value="1.0">|<input type="radio" name="amount" id="amount_1.0" value="1.0">'

s = html[/^S:(.*)/, 1]
raise "mixed symbol/string duplicate option keys must keep final value: #{s.inspect}" unless s == '<input type="radio" name="color" id="color_blue" value="blue">'

t = html[/^T:(.*)/, 1]
expected_checked = '<input type="radio" name="color" id="color_blue" value="blue" checked="checked">'
raise ":false / :FALSE must remain truthy on both inline and fallback paths: #{t.inspect}" unless t == [expected_checked, expected_checked, expected_checked, expected_checked].join("|")

u = html[/^U:(.*)/, 1]
expected_weird = '<input type="radio" name="color" id="color_blue" value="blue" x_y="v">'
expected_nested_weird = '<input type="radio" name="color" id="color_blue" value="blue" data-x_y="v">'
expected_class_array_weird = '<input type="radio" name="color" id="color_blue" value="blue" class="a b" x_y="v">'
raise "blank/quoted attribute names must match runtime xml_name_escape rules: #{u.inspect}" unless u == [expected_weird, expected_weird, expected_nested_weird, expected_class_array_weird].join("|")

v = html[/^V:(.*)/, 1]
raise "sequential mixed-type radio_button_tag calls failed: #{v.inspect}" unless v == '<input type="radio" name="a" id="a_1" value="1">|<input type="radio" name="b" id="b_blue" value="blue">'
"##,
    )
    .assert_passes();

    // Verify ApplicationHelper#radio_button_tag takes precedence over built-in lowering.
    let ov_override = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/radios_custom\", to: \"radios_custom#show\"\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/helpers/application_helper.rb",
            r##"
module ApplicationHelper
  def radio_button_tag(name, value, _checked = false, _opts = {})
    "<custom-radio data-name=\"#{name}\" data-value=\"#{value}\"></custom-radio>".html_safe
  end
end
"##,
        )
        .write(
            "app/controllers/radios_custom_controller.rb",
            "class RadiosCustomController < ApplicationController\n  def show; end\nend\n",
        )
        .write(
            "app/views/radios_custom/show.html.erb",
            "<%= radio_button_tag :color, \"blue\" %>\n",
        );
    ov_override
        .run_ruby(
            r##"
require "stringio"
status, _h, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/radios_custom",
  "QUERY_STRING" => "",
  "rack.input" => StringIO.new("")
)
html = body.join
raise "expected 200, got #{status}: #{html.inspect}" unless status == 200
raise "app helper radio_button_tag override was ignored:\n#{html}" unless html.include?('<custom-radio data-name="color" data-value="blue"></custom-radio>')
"##,
        )
        .assert_passes();
}

#[test]
fn dynamic_radio_button_tag_provides_sanitize_to_id_and_fallback_on_rust_and_ts_targets() {
    let make_ov = || {
        emit_and_run::empty_app()
            .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
            .write(
                "config/routes.rb",
                "Rails.application.routes.draw do\n  get \"/radios_rust\", to: \"radios_rust#show\"\nend\n",
            )
            .write(
                "app/controllers/application_controller.rb",
                "class ApplicationController < ActionController::Base\nend\n",
            )
            .write(
                "app/controllers/radios_rust_controller.rb",
                "class RadiosRustController < ApplicationController\n  def show\n    @field = \"choice[a]\"\n    @opt = \"opt 1\"\n    @emoji = \"🍎\"\n  end\nend\n",
            )
            .write(
                "app/views/radios_rust/show.html.erb",
                "<% opts = { id: \"custom\" }; n = 1; s = \"blue\" %>\n<%= radio_button_tag @field, @opt %>\n<%= radio_button_tag :color, @emoji %>\n<%= radio_button_tag :color, \"blue\", opts %>\n<%= radio_button_tag :a, n %>\n<%= radio_button_tag :b, s %>\n<%= radio_button_tag :color, \"blue\", { class: [\"a\", \"b\"], \"x y\" => \"v\", \" \" => \"drop\" } %>\n",
            )
    };

    let (tree_rs, errors_rs) = make_ov().emit(BuildTarget::Rust);
    assert!(errors_rs.is_empty(), "rust emit failed:\n{}", errors_rs.join("\n"));
    let vh_rs = std::fs::read_to_string(tree_rs.join("src/view_helpers.rs"))
        .expect("read emitted src/view_helpers.rs");
    for fn_sig in [
        "pub fn sanitize_id_byte(",
        "pub fn sanitize_to_id(",
        "pub fn name_attr(",
        "pub fn attr_falsy_pred(",
        "pub fn radio_button_tag_build(",
        "pub fn radio_button_tag_3(",
        "pub fn radio_button_tag_4(",
    ] {
        assert!(
            vh_rs.contains(fn_sig),
            "expected Rust ViewHelpers to define `{fn_sig}`:\n{vh_rs}"
        );
    }
    // Single-pass byte traversal (no quadratic `.chars().skip(i)` inside sanitize_to_id).
    let sanitize_start = vh_rs.find("pub fn sanitize_to_id(").unwrap();
    let sanitize_slice = &vh_rs[sanitize_start..(sanitize_start + 500).min(vh_rs.len())];
    assert!(
        !sanitize_slice.contains(".chars().skip("),
        "sanitize_to_id must not use quadratic char slicing on Rust:\n{sanitize_slice}"
    );
    // Remove noisy debug eprintln; verify emitted Rust view calls radio_button_tag_3
    // with serde_json::Value conversion and verify TS uses UTF-8 byte traversal.
    let rs_view = std::fs::read_to_string(tree_rs.join("src/views/radios_rust_show.rs"))
        .or_else(|_| {
            // Find whichever src/ file defines the view render function.
            let mut found = String::new();
            let mut stack = vec![tree_rs.join("src")];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(dir).unwrap() {
                    let p = entry.unwrap().path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.extension().is_some_and(|e| e == "rs")
                        && p.file_name().is_some_and(|n| n != "view_helpers.rs")
                    {
                        let txt = std::fs::read_to_string(&p).unwrap();
                        if txt.contains("radio_button_tag_3") {
                            found = txt;
                            break;
                        }
                    }
                }
            }
            Ok::<String, std::io::Error>(found)
        })
        .unwrap();
    assert!(
        rs_view.contains("radio_button_tag_3("),
        "expected Rust view to call ViewHelpers::radio_button_tag_3:\n{rs_view}"
    );
    assert!(
        rs_view.contains("serde_json::Value::Object("),
        "expected Rust view to coerce HashMap opts into serde_json::Value::Object:\n{rs_view}"
    );
    // Unsafe option names escape inline without dropping `class:` array normalization on Rust.
    assert!(
        rs_view.contains("class=\\\"{}\\\" x_y=\\\"{}\\\">\", \"a b\", \"v\"")
            || (rs_view.contains("class=\\\"a b\\\"") && rs_view.contains("x_y=\\\"v\\\"")),
        "expected Rust view to preserve inline class-array normalization alongside escaped attr names:\n{rs_view}"
    );
    assert!(
        !rs_view.contains("drop"),
        "expected blank-name attribute to be omitted inline on Rust:\n{rs_view}"
    );
    // Sequential radio_button_tag calls in the same render method must mint
    // distinct temporary names so mixed-type values (i64 then String) never
    // reuse one Rust binding.
    let value_temp_decls: Vec<&str> = rs_view
        .lines()
        .filter(|l| l.contains("let ") && l.contains("rh_radio_value_"))
        .collect();
    assert!(
        value_temp_decls.len() >= 4,
        "expected distinct `let rh_radio_value_*` bindings for each dynamic radio value:\n{rs_view}"
    );
    let mut distinct_names = std::collections::HashSet::new();
    for decl in &value_temp_decls {
        let name = decl
            .split("rh_radio_value_")
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next())
            .unwrap_or("");
        assert!(
            distinct_names.insert(name.to_string()),
            "duplicate rh_radio_value temp binding `{name}` in same Rust render method:\n{rs_view}"
        );
    }

    let (tree_ts, errors_ts) = make_ov().emit(BuildTarget::Typescript);
    assert!(errors_ts.is_empty(), "ts emit failed:\n{}", errors_ts.join("\n"));
    let vh_ts = std::fs::read_to_string(tree_ts.join("src/view_helpers.ts"))
        .expect("read emitted src/view_helpers.ts");
    assert!(
        vh_ts.contains("sanitizeIdByte") || vh_ts.contains("sanitize_id_byte"),
        "expected TS view_helpers.ts to emit UTF-8 byte sanitizer:\n{vh_ts}"
    );
    assert!(
        vh_ts.contains("radioButtonTag3") || vh_ts.contains("radio_button_tag_3"),
        "expected TS view_helpers.ts to emit radio_button_tag_3:\n{vh_ts}"
    );
}
