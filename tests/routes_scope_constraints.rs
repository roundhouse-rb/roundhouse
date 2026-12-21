//! Segment requirements on `scope` (`scope "rooms/:room_id", constraints: { room_id: /…/ }`
//! and bare Regexp options like `scope "(:locale)", locale: /en|fr/`) propagate into every
//! route the scope flattens to, matching `constraints(…) do … end` inside the scope
//! (roundhouse-rb/roundhouse#2438, item 1).

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;
#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/scratch.rs"]
mod scratch;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Command;

use roundhouse::App;
use roundhouse::ingest::{IngestError, ingest_app_from_tree, ingest_routes, prism};
use roundhouse::lower::routes::{FlatRoute, flatten_routes, flatten_routes_for_helpers};
use roundhouse::project::BuildTarget;

fn draw(body: &str) -> String {
    format!("Rails.application.routes.draw do\n{body}end\n")
}

fn ingest(body: &str) -> Result<roundhouse::dialect::RouteTable, IngestError> {
    let source = draw(body);
    let (result, _) = prism::scope(|| ingest_routes(source.as_bytes(), "config/routes.rb"));
    result
}

fn flat(body: &str) -> Vec<FlatRoute> {
    let mut app = App::default();
    app.routes = ingest(body).expect("ingest routes");
    flatten_routes(&app)
}

fn cleanup_scratch(path: &std::path::Path) {
    if std::env::var_os("ROUNDHOUSE_KEEP_EMITTED").is_none() {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn emitted(routes: String, target: BuildTarget) -> Result<Vec<(String, String)>, String> {
    std::thread::spawn(move || {
        let root = scratch::dir("routes-scope-constraints");
        let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
        for (path, source) in [
            ("config/routes.rb", routes.as_str()),
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n"),
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n"),
            (
                "app/controllers/pages_controller.rb",
                "class PagesController < ApplicationController\n  def show = head(:ok)\n  def seen = head(:ok)\nend\n",
            ),
            (
                "app/controllers/tickets_controller.rb",
                "class TicketsController < ApplicationController\n  def show = head(:ok)\nend\n",
            ),
        ] {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), source).unwrap();
            tree.insert(path.into(), source.as_bytes().to_vec());
        }
        let app = ingest_app_from_tree(tree).map_err(|e| e.to_string());
        let files = app.and_then(|app| roundhouse::project::target_files(&app, &root, target));
        cleanup_scratch(&root);
        Ok(files?
            .into_iter()
            .filter(|(path, _)| !(target == BuildTarget::Futamura && path == "config/routes.rb"))
            .collect())
    })
    .join()
    .expect("emit thread")
}

fn difference(
    scope_out: &Result<Vec<(String, String)>, String>,
    hand_out: &Result<Vec<(String, String)>, String>,
) -> String {
    let (Ok(left), Ok(right)) = (scope_out, hand_out) else {
        return format!("scope: {:?}\nhand-written: {:?}\n", scope_out.as_ref().err(), hand_out.as_ref().err());
    };
    let (left, right): (BTreeMap<_, _>, BTreeMap<_, _>) =
        (left.iter().map(|(p, t)| (p, t)).collect(), right.iter().map(|(p, t)| (p, t)).collect());
    let only = |a: &BTreeMap<&String, &String>, b: &BTreeMap<&String, &String>| {
        a.keys().filter(|path| !b.contains_key(*path)).take(8).map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
    };
    let mut out = format!(
        "only in scope form: [{}]\nonly in hand-written form: [{}]\n",
        only(&left, &right),
        only(&right, &left)
    );
    if let Some((path, text)) = left.iter().find(|(path, text)| right.get(*path).is_some_and(|other| other != *text)) {
        let other = right[path];
        if let Some((line, (a, b))) = text.lines().chain(["<end>"]).zip(other.lines().chain(["<end>"])).enumerate().find(|(_, (a, b))| a != b) {
            out += &format!("first differing file {path}, line {}:\n  scope:        {a:.200}\n  hand-written: {b:.200}\n", line + 1);
        } else {
            out += &format!("first differing file {path}: {} vs {} bytes (line endings / trailing newline)\n", text.len(), other.len());
        }
    }
    out
}

/// Every constrained `scope` spelling emits the exact same files as the
/// hand-written `constraints(…) do … end` form on every transpile target.
#[test]
fn scope_form_emits_the_same_files_as_hand_written_constraints_on_all_targets() {
    let pairs = [
        (
            draw("  scope \"rooms/:room_id\", constraints: { room_id: /room_[a-z0-9]+/ } do\n    get \"status\", to: \"pages#show\"\n  end\n"),
            draw("  scope \"rooms/:room_id\" do\n    constraints(room_id: /room_[a-z0-9]+/) do\n      get \"status\", to: \"pages#show\"\n    end\n  end\n"),
        ),
        (
            draw("  scope constraints: { id: /\\d+/ } do\n    get \":id/live\", to: \"pages#show\"\n  end\n"),
            draw("  constraints(id: /\\d+/) do\n    get \":id/live\", to: \"pages#show\"\n  end\n"),
        ),
        (
            draw("  scope \"(:locale)\", as: :localized, locale: /en|fr/ do\n    get \"status\", to: \"pages#show\"\n  end\n"),
            draw("  scope \"(:locale)\", as: :localized do\n    constraints(locale: /en|fr/) do\n      get \"status\", to: \"pages#show\"\n    end\n  end\n"),
        ),
        (
            draw("  scope \"orgs/:org_id\", constraints: { org_id: /org_\\d+/ } do\n    get \"info\", to: \"pages#show\"\n    scope constraints: { kind: /[a-z]+/ } do\n      get \":kind/check\", to: \"pages#seen\"\n    end\n    get \"override\", to: \"pages#show\", constraints: { org_id: /special/ }\n  end\n"),
            draw("  scope \"orgs/:org_id\" do\n    constraints(org_id: /org_\\d+/) do\n      get \"info\", to: \"pages#show\"\n      constraints(kind: /[a-z]+/) do\n        get \":kind/check\", to: \"pages#seen\"\n      end\n      get \"override\", to: \"pages#show\", constraints: { org_id: /special/ }\n    end\n  end\n"),
        ),
        (
            draw("  scope \"items/:code\", constraints: { code: /[a-z]+/ } do\n    post \"build\", to: \"pages#show\"\n    put \"replace\", to: \"pages#show\"\n    patch \"edit\", to: \"pages#show\"\n    delete \"drop\", to: \"pages#show\"\n    match \"any\", to: \"pages#seen\", via: [:get, :post]\n  end\n"),
            draw("  scope \"items/:code\" do\n    constraints(code: /[a-z]+/) do\n      post \"build\", to: \"pages#show\"\n      put \"replace\", to: \"pages#show\"\n      patch \"edit\", to: \"pages#show\"\n      delete \"drop\", to: \"pages#show\"\n      match \"any\", to: \"pages#seen\", via: [:get, :post]\n    end\n  end\n"),
        ),
        (
            draw("  scope \"teams/:team\", team: /[A-Z]+/ do\n    constraints(zone: /[a-z]+/) do\n      get \":zone/read\", to: \"pages#show\", as: :team_zone\n    end\n  end\n"),
            draw("  scope \"teams/:team\" do\n    constraints(team: /[A-Z]+/) do\n      constraints(zone: /[a-z]+/) do\n        get \":zone/read\", to: \"pages#show\", as: :team_zone\n      end\n    end\n  end\n"),
        ),
        (
            draw("  scope \"a/:a\", a: /[A-Z]+/ do\n    constraints(b: /[a-z]+/) do\n      scope \":c\", c: /c\\d+/ do\n        get \":b/read\", to: \"pages#show\"\n      end\n    end\n  end\n"),
            draw("  scope \"a/:a\" do\n    constraints(a: /[A-Z]+/) do\n      constraints(b: /[a-z]+/) do\n        scope \":c\" do\n          constraints(c: /c\\d+/) do\n            get \":b/read\", to: \"pages#show\"\n          end\n        end\n      end\n    end\n  end\n"),
        ),
    ];

    for (scope_form, hand_written) in &pairs {
        for &target in BuildTarget::TRANSPILE {
            if target == BuildTarget::Futamura {
                continue;
            }
            let left = emitted(scope_form.clone(), target);
            let right = emitted(hand_written.clone(), target);
            let left_files = left.as_ref().unwrap_or_else(|err| {
                panic!("{target:?}: scope form failed to emit: {err}\n{scope_form}")
            });
            let right_files = right.as_ref().unwrap_or_else(|err| {
                panic!("{target:?}: hand-written form failed to emit: {err}\n{hand_written}")
            });
            assert!(
                left_files == right_files,
                "{target:?}: scope form differs from hand-written constraints\n{}\n--- scope ---\n{scope_form}\n--- hand-written ---\n{hand_written}",
                difference(&left, &right)
            );
        }
    }

    // Futamura requires the CLI whole-route planner: emit every fixture pair via
    // `--target futamura`, confirm each lowers its GET action with the encoded
    // segment matcher (not just the param name), and compare both lowered files.
    let enc = |entries: &[(&str, &str)]| {
        let compiled: Vec<(String, String)> = entries
            .iter()
            .map(|(k, rx)| (k.to_string(), roundhouse::lower::segment_pattern::compile(rx).unwrap()))
            .collect();
        roundhouse::lower::segment_pattern::encode_route_constraints(&compiled)
    };
    let expected_futamura: Vec<(&str, String)> = vec![
        ("pages#show", enc(&[("room_id", "room_[a-z0-9]+")])),
        ("pages#show", "\"id\"".to_string()),
        ("pages#show", enc(&[("locale", "en|fr")])),
        ("pages#show", enc(&[("kind", "[a-z]+"), ("org_id", "org_\\d+")])),
        ("pages#seen", enc(&[("code", "[a-z]+")])),
        ("pages#show", enc(&[("zone", "[a-z]+"), ("team", "[A-Z]+")])),
        ("pages#show", enc(&[("c", "c\\d+"), ("b", "[a-z]+"), ("a", "[A-Z]+")])),
    ];
    let work = scratch::dir("routes-scope-futamura-eq");
    let emit_futamura = |label: &str, routes: &str, action: &str, marker: &str| {
        let (src, out) = (work.join(format!("src_{label}")), work.join(format!("out_{label}")));
        for (path, content) in [
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n"),
            ("config/database.yml", "test:\n  adapter: sqlite3\n  database: \":memory:\"\n"),
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
            ("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show = render(plain: \"page\")\n  def seen = render(plain: \"seen\")\nend\n"),
            ("config/routes.rb", routes),
        ] {
            std::fs::create_dir_all(src.join(path).parent().unwrap()).unwrap();
            std::fs::write(src.join(path), content).unwrap();
        }
        let run = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", "futamura", "-o"]).arg(&out).arg(&src)
            .output().expect("run roundhouse --target futamura");
        assert!(run.status.success(), "{label}: {}", String::from_utf8_lossy(&run.stderr));
        let init = std::fs::read_to_string(out.join("config/initializers/futamura_routes.rb"))
            .unwrap_or_else(|_| panic!("{label}: missing futamura_routes.rb"));
        assert!(init.contains(action), "{label}: {action} not lowered:\n{init}");
        let table = std::fs::read_to_string(out.join("vendor/futamura/lowered/config/routes.rb"))
            .unwrap_or_else(|_| panic!("{label}: missing lowered route table"));
        assert!(table.contains(marker), "{label}: lowered route missing matcher {marker:?}:\n{table}");
        (init, table)
    };
    for (idx, ((scope_form, hand_written), (action, marker))) in pairs.iter().zip(&expected_futamura).enumerate() {
        let (scope_init, scope_table) = emit_futamura(&format!("scope_{idx}"), scope_form, action, marker);
        let (hand_init, hand_table) = emit_futamura(&format!("hand_{idx}"), hand_written, action, marker);
        assert_eq!(scope_init, hand_init, "pair {idx}: Futamura futamura_routes.rb differs");
        assert_eq!(scope_table, hand_table, "pair {idx}: Futamura lowered route table differs");
    }
    cleanup_scratch(&work);
}

const DISPATCH_ROUTES: &str = r#"ROOM_CODE = /code_\d+/

Rails.application.routes.draw do
  scope "rooms/:room_id", constraints: { room_id: /room_[a-z0-9]+/ } do
    get "status", to: "rooms#room"
  end

  scope constraints: { id: /\d+/ } do
    get ":id/live", to: "rooms#live"
  end

  scope "(:locale)", as: :localized, locale: /en|fr/ do
    get "status", to: "rooms#localized"
  end

  scope "items/:code", constraints: { code: /\d+/ } do
    get "show", to: "rooms#item", constraints: { code: /[a-z]+/ }
  end

  scope "nested/:a", constraints: { a: /\d+/ } do
    scope ":b", constraints: { b: /[a-z]+/ } do
      get "check", to: "rooms#nested"
    end
  end

  scope "(:lang)/zones/:zone_id", lang: /en|de/, constraints: { zone_id: /z\d+/ } do
    get "ping", to: "rooms#zone"
  end

  scope "orgs/:org_id", constraints: { org_id: /org_\d+/ } do
    scope "deep" do
      get "tickets/:id", to: "tickets#show"
    end
  end

  scope "pods/:pod_id", constraints: { pod_id: /pod_[a-z]+/ } do
    { ping: "ping", health: "health" }.each do |path, action|
      get path, to: "rooms##{action}"
    end
  end

  scope "const/:room_id", constraints: { room_id: ROOM_CODE } do
    get "show", to: "rooms#room"
  end

  scope "kinds/:kind", constraints: { kind: "main" } do
    get "info", to: "rooms#kind"
  end
end
"#;

const ROOMS_CONTROLLER: &str = r#"class RoomsController < ApplicationController
  def room = render(plain: "room:#{params[:room_id]}")
  def live = render(plain: "live:#{params[:id]}")
  def localized = render(plain: "loc:#{params[:locale]}")
  def item = render(plain: "item:#{params[:code]}")
  def nested = render(plain: "nested:#{params[:a]}:#{params[:b]}")
  def mix = render(plain: "mix:#{params[:k]}")
  def zone = render(plain: "zone:#{params[:lang]}:#{params[:zone_id]}")
  def ping = render(plain: "ping:#{params[:pod_id]}")
  def health = render(plain: "health:#{params[:pod_id]}")
  def kind = render(plain: "kind:#{params[:kind]}")
  def export = render(plain: "export:#{params[:format]}")
  def pair = render(plain: "pair:#{params[:id]}:#{params[:b]}")
  def author = render(plain: "author:#{params[:slug]}")
  def page = render(plain: "page")
end
"#;

const TICKETS_CONTROLLER: &str = r#"class TicketsController < ApplicationController
  def show = render(plain: "ticket:#{params[:org_id]}:#{params[:id]}")
end
"#;

const REQUEST_CASES: &[(&str, &str)] = &[
    ("/rooms/room_1/status", "200|room:room_1"),
    ("/rooms/other/status", "404|"),
    ("/12/live", "200|live:12"),
    ("/abc/live", "404|"),
    ("/en/status", "200|loc:en"),
    ("/fr/status", "200|loc:fr"),
    ("/status", "200|loc:"),
    ("/xx/status", "404|"),
    ("/items/abc/show", "200|item:abc"),
    ("/items/12/show", "404|"),
    ("/nested/12/ab/check", "200|nested:12:ab"),
    ("/nested/12/34/check", "404|"),
    ("/nested/ab/cd/check", "404|"),
    ("/en/zones/z7/ping", "200|zone:en:z7"),
    ("/zones/z7/ping", "200|zone::z7"),
    ("/xx/zones/z7/ping", "404|"),
    ("/en/zones/bad/ping", "404|"),
    ("/orgs/org_1/deep/tickets/5", "200|ticket:org_1:5"),
    ("/orgs/bad/deep/tickets/5", "404|"),
    ("/pods/pod_a/ping", "200|ping:pod_a"),
    ("/pods/pod_a/health", "200|health:pod_a"),
    ("/pods/123/ping", "404|"),
    ("/const/code_9/show", "200|room:code_9"),
    ("/const/bad/show", "404|"),
    ("/kinds/main/info", "200|kind:main"),
    ("/kinds/other/info", "404|"),
];

fn assertions_for(cases: &[(&str, &str)]) -> String {
    cases
        .iter()
        .map(|(path, want)| format!("got = req({path:?}); raise \"#{{{path:?}}}: got #{{got.inspect}}, want #{{{want:?}.inspect}}\" unless got == {want:?}\n"))
        .collect()
}

fn assert_ruby_and_rails_match(routes: &str, cases: &[(&str, &str)], rails_only: bool) {
    let assertions = assertions_for(cases);
    let oracle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/rails_oracle.rb");
    let rails_script = format!(
        r##"require {oracle:?}
unless RailsOracle.available?("railties", "actionpack")
  warn "skipping Rails control: #{{RailsOracle.label}} with railties and actionpack is required"
  exit 77
end
RailsOracle.activate("railties", "actionpack")
puts "oracle=#{{RailsOracle.label}}"
require "rails"
require "action_controller/railtie"
require "rack/mock"
class ScopeConstraintOracleApp < Rails::Application
  config.load_defaults 8.1
  config.eager_load = false
  config.secret_key_base = "scope-constraint-oracle"
  config.logger = Logger.new(File::NULL)
end
ScopeConstraintOracleApp.initialize!
class ApplicationController < ActionController::API; end
{rooms}
{tickets}
{routes}
routes = Rails.application.routes
def req_with(routes, path)
  status, _headers, body = routes.call(Rack::MockRequest.env_for(path))
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
define_method(:req) {{ |path| req_with(routes, path) }}
{assertions}puts "Rails agrees"
"##,
        rooms = ROOMS_CONTROLLER,
        tickets = TICKETS_CONTROLLER,
    );
    let output = match Command::new("ruby").args(["-e", &rails_script]).output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            prerequisite::missing("ruby executable on PATH is required for Rails oracle control");
            return;
        }
        Err(e) => panic!("failed to launch ruby for Rails oracle control: {e}"),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(77) {
        prerequisite::missing(stderr.trim());
    } else {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let oracle_label = stdout
            .lines()
            .find_map(|line| line.strip_prefix("oracle="))
            .unwrap_or("configured Rails oracle");
        assert!(
            output.status.success() && stdout.contains("Rails agrees"),
            "{oracle_label} disagreed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
        );
    }
    if rails_only {
        return;
    }
    let script = format!(
        r#"require "stringio"
def req(path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER)
        .write("app/controllers/tickets_controller.rb", TICKETS_CONTROLLER)
        .write("config/routes.rb", routes)
        .run_ruby(&script)
        .assert_passes();
}

#[test]
fn emitted_ruby_app_enforces_scope_segment_constraints() {
    let assertions = assertions_for(REQUEST_CASES);
    let script = format!(
        r#"require "stringio"
def req(path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER)
        .write("app/controllers/tickets_controller.rb", TICKETS_CONTROLLER)
        .write("config/routes.rb", DISPATCH_ROUTES)
        .run_ruby(&script)
        .assert_passes();
}

/// Control: Rails 8.1.4 answers every request in `REQUEST_CASES` identically,
/// in an initialized app with `load_defaults 8.1`.
#[test]
fn rails_answers_the_scope_constraint_cases() {
    assert_ruby_and_rails_match(DISPATCH_ROUTES, REQUEST_CASES, true);
}

/// Narrowed scope rule: a scope's segment requirement applies only to plain
/// verb routes through nested plain `scope`s that do not re-name the key.
/// `resources`, `resource`, `namespace`, `concern`/`concerns`, `root`,
/// `format:`, and any subtree under a nested `scope` or `constraints(...) do`
/// block that names the same key all keep main's exact handling.
#[test]
fn excluded_blocks_and_shadowing_subtrees_keep_main_handling() {
    // CodeRabbit Repair 4 majors 1–3, minor `format`, and all excluded DSL blocks
    // (`resources`, `resource`, `namespace`, `concern`/`concerns`, `root`) + shadowing subtrees.
    let body = r#"  concern :pingable do
    get "ping", to: "rooms#live"
  end

  # CodeRabbit major 1: resources with local bare regex inside constrained scope -> main's output.
  scope "cr1", constraints: { id: /\d+/ } do
    resources :tickets, only: [:show], id: /[a-z]+/
  end

  # CodeRabbit major 2: constraints(...) do wrapping scope naming the same key -> main's output.
  constraints(id: /\d+/) do
    scope "cr2/:id", id: /unused/i do
      get "live", to: "rooms#live"
    end
  end

  # CodeRabbit major 3: nested resource under constrained scope -> main's output.
  scope "cr3", constraints: { id: /\d+/ } do
    resources :tickets, only: [:show] do
      resource :badge, only: [:show]
      member { get :ping, to: "rooms#live" }
    end
  end

  # A scope's constraints: { format: } holds for every route under it, one with its own format: too (railties 8.1).
  scope "formats", constraints: { format: /xml/ } do
    get "report", to: "rooms#export", format: /json/
    get "plain", to: "rooms#export"
  end

  # Excluded blocks: namespace, concerns, root -> main's output.
  scope "ns/:id", constraints: { id: /\d+/ } do
    namespace :admin do
      get "live", to: "rooms#live"
    end
  end
  scope "conc/:id", constraints: { id: /\d+/ } do
    concerns :pingable
  end
  scope "rt/:id", constraints: { id: /\d+/ } do
    root to: redirect("/home"), as: :scoped_redirect_root
  end

  # Shadowing subtrees: inner scope or constraints(...) naming the same key keeps main's output;
  # sibling routes outside the inner block and unshadowed keys keep the scope constraint.
  scope "nest1/:id", id: /\d+/ do
    scope constraints: { id: /[a-z]+/ } do
      get "live", to: "rooms#live"
    end
    get "outer", to: "rooms#live"
  end
  scope "nest2/:id", id: /\d+/ do
    constraints(id: /[a-z]+/) do
      get "live", to: "rooms#live"
    end
  end
  scope "nest3/:id", id: /\d+/ do
    scope id: /[a-z]+/ do
      get "live", to: "rooms#live"
    end
  end
  scope "nest4/:id", id: /\d+/ do
    scope constraints: { id: /foo/ } do
      get "live", to: "rooms#live", constraints: { id: /[a-z]+/ }
    end
  end
  scope "nest6/:a", a: /\d+/ do
    scope constraints: { a: /[a-z]+/, b: /[a-z]+/ } do
      get ":b/check", to: "rooms#nested"
    end
  end
  scope "nest7/:id", constraints: { id: /\d+/ } do
    constraints(id: /[a-z]+/) do
      get "live", to: "rooms#live"
    end
  end
  # CodeRabbit Repair 5 major: hash splat / non-plain options mask EVERY key for the subtree.
  scope "splat/:id", id: /\d+/ do
    scope constraints: { **{ id: /[a-z]+/ } } do
      get "live", to: "rooms#live"
      scope ":tag", tag: /[a-z]+/ do
        get "deep", to: "rooms#live"
      end
    end
    scope(**EXTRA_RULES) do
      get "kw_splat", to: "rooms#live"
    end
    scope constraints: { dynamic_key => /[a-z]+/ } do
      get "computed_key", to: "rooms#live"
    end
    constraints({ **{ id: /[a-z]+/ } }) do
      get "block_splat", to: "rooms#live"
    end
    get "outer", to: "rooms#live"
  end

  # CodeRabbit Repair 5 minor: same scope naming a key in both `constraints:` and bare keeps main's handling.
  scope "dflt/:id", constraints: { id: /\d+/ }, id: "12" do
    get "live", to: "rooms#live"
  end
  scope "mix1/:k", constraints: { k: /\d+/ }, k: /[a-z]+/ do
    get "show", to: "rooms#mix"
  end
  scope "mix2/:k", k: /[a-z]+/, constraints: { k: /\d+/ } do
    get "show", to: "rooms#mix"
  end
"#;
    let flat_routes = flat(body);
    let find = |path: &str| {
        flat_routes
            .iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("missing {path}: {flat_routes:#?}"))
    };

    // Unconstrained (main's exact output) for excluded constructs, non-plain option subtrees, and shadowed scopes:
    for path in [
        "/cr1/tickets/:id",
        "/cr3/tickets/:id",
        "/cr3/tickets/:ticket_id/badge",
        "/cr3/tickets/:id/ping",
        "/ns/:id/admin/live",
        "/conc/:id/ping",
        "/rt/:id",
        "/nest1/:id/live",
        "/nest3/:id/live",
        "/splat/:id/live",
        "/splat/:id/:tag/deep",
        "/splat/:id/kw_splat",
        "/splat/:id/computed_key",
        "/splat/:id/block_splat",
        "/dflt/:id/live",
        "/mix1/:k/show",
        "/mix2/:k/show",
    ] {
        let r = find(path);
        assert!(
            r.int_params.is_empty() && r.constraints.is_empty() && r.seg_patterns.is_empty(),
            "{path} must keep main's unconstrained output: {r:#?}"
        );
    }

    for path in ["/formats/report", "/formats/plain"] {
        let r = find(path);
        assert!(r.refused.is_none() && r.seg_patterns.iter().any(|(name, _)| name == "format"), "{path}: {r:#?}");
    }

    // Sibling after masked-all splat subtree keeps outer `\d+`:
    let splat_outer = find("/splat/:id/outer");
    assert_eq!(splat_outer.int_params, vec!["id".to_string()], "{splat_outer:#?}");

    // Non-literal Hash `constraints: EXTRA_RULES` inside constrained scope stays guarded with no inherited `id` constraint:
    let mut const_hash_app = App::default();
    const_hash_app.routes = ingest(
        "  scope \"splat/:id\", id: /\\d+/ do\n    scope constraints: EXTRA_RULES do\n      get \"const_hash\", to: \"rooms#live\"\n    end\n  end\n",
    )
    .expect("const hash scope");
    assert!(flatten_routes(&const_hash_app).is_empty(), "EXTRA_RULES route must stay guarded");
    let const_helpers = flatten_routes_for_helpers(&const_hash_app);
    assert_eq!(const_helpers.len(), 1, "{const_helpers:#?}");
    assert!(const_helpers[0].int_params.is_empty() && const_helpers[0].constraints.is_empty(), "{const_helpers:#?}");

    // CodeRabbit major 2: outer `constraints(id: /\d+/)` keeps main's `\d+`!
    let cr2 = find("/cr2/:id/live");
    assert_eq!(cr2.int_params, vec!["id".to_string()], "{cr2:#?}");
    assert!(cr2.constraints.is_empty(), "{cr2:#?}");

    // Outer sibling outside shadowing inner scope keeps `\d+`:
    let nest1_outer = find("/nest1/:id/outer");
    assert_eq!(nest1_outer.int_params, vec!["id".to_string()], "{nest1_outer:#?}");

    // `constraints(id: /[a-z]+/)` and route-local `constraints: { id: /[a-z]+/ }` keep `[a-z]+`:
    for path in ["/nest2/:id/live", "/nest4/:id/live", "/nest7/:id/live"] {
        let r = find(path);
        assert_eq!(r.constraints, vec![("id".to_string(), "[a-z]+".to_string())], "{path}: {r:#?}");
        assert!(r.int_params.is_empty(), "{path}: {r:#?}");
    }

    // Per-key shadowing: `a` keeps main's output while unshadowed `b` keeps `[a-z]+`:
    let nest6 = find("/nest6/:a/:b/check");
    assert!(nest6.int_params.is_empty(), "{nest6:#?}");
    assert_eq!(nest6.constraints, vec![("b".to_string(), "[a-z]+".to_string())], "{nest6:#?}");

    // Runtime check on emitted Ruby app for the three CodeRabbit majors, minor `format`, and shadowing:
    let runtime_routes = r#"Rails.application.routes.draw do
  scope "cr1", constraints: { id: /\d+/ } do
    resources :tickets, only: [:show], id: /[a-z]+/
  end
  constraints(id: /\d+/) do
    scope "cr2/:id", id: /unused/i do
      get "live", to: "rooms#live"
    end
  end
  scope "cr3", constraints: { id: /\d+/ } do
    resources :tickets, only: [:show] do
      resource :badge, only: [:show]
    end
  end
  scope "formats", constraints: { format: /xml/ } do
    get "report", to: "rooms#export", format: /json/
  end
  scope "nest1/:id", id: /\d+/ do
    scope constraints: { id: /[a-z]+/ } do
      get "live", to: "rooms#live"
    end
    get "outer", to: "rooms#live"
  end
  scope "items/:id", id: /\d+/ do
    scope constraints: { **{ id: /[a-z]+/ } } do
      get "live", to: "rooms#live"
    end
    get "outer", to: "rooms#live"
  end
end
"#;
    let runtime_cases: &[(&str, &str)] = &[
        ("/cr1/tickets/abc", "200|ticket::abc"),
        ("/cr1/tickets/123", "200|ticket::123"),
        ("/cr2/123/live", "200|live:123"),
        ("/cr2/abc/live", "404|"),
        ("/cr3/tickets/abc", "200|ticket::abc"),
        ("/cr3/tickets/abc/badge", "200|badge:abc"),
        ("/formats/report.xml", "200|export:xml"),
        ("/formats/report.json", "404|"),
        ("/nest1/123/live", "200|live:123"),
        ("/nest1/abc/live", "200|live:abc"),
        ("/nest1/123/outer", "200|live:123"),
        ("/nest1/abc/outer", "404|"),
        ("/items/abc/live", "200|live:abc"),
        ("/items/123/live", "200|live:123"),
        ("/items/123/outer", "200|live:123"),
        ("/items/abc/outer", "404|"),
    ];
    let assertions = assertions_for(runtime_cases);
    let script = format!(
        r#"require "stringio"
def req(path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER)
        .write("app/controllers/tickets_controller.rb", TICKETS_CONTROLLER)
        .write("app/controllers/badges_controller.rb", "class BadgesController < ApplicationController\n  def show = render(plain: \"badge:#{params[:ticket_id]}\")\nend\n")
        .write("config/routes.rb", runtime_routes)
        .run_ruby(&script)
        .assert_passes();
}

/// Same-scope duplicate keys (`constraints:` + bare option on the same key)
/// never fail ingest and keep main's handling for that key, while unconflicting
/// sibling keys on the same scope still enforce their constraints.
#[test]
fn shadowed_modifier_constraint_is_overridden_before_rejection() {
    let flat_routes = flat(
        "  scope \"shadow1/:id\", constraints: { id: /unused/i }, id: /\\d+/ do\n    get \"live\", to: \"rooms#live\"\n  end\n  scope \"shadow2/:id\", constraints: { id: /unused/i, b: /[a-z]+/ }, id: /\\d+/ do\n    get \":b/check\", to: \"rooms#pair\"\n  end\n  scope \"shadow3/:id\", id: /\\d+/ do\n    scope constraints: { id: /unused/i } do\n      get \"live\", to: \"rooms#live\"\n    end\n  end\n",
    );
    assert_eq!(flat_routes.len(), 3, "{flat_routes:#?}");
    assert!(flat_routes[0].int_params.is_empty() && flat_routes[0].constraints.is_empty(), "{:#?}", flat_routes[0]);
    assert!(flat_routes[1].int_params.is_empty(), "{:#?}", flat_routes[1]);
    assert_eq!(flat_routes[1].constraints, vec![("b".to_string(), "[a-z]+".to_string())], "{:#?}", flat_routes[1]);
    assert!(flat_routes[2].int_params.is_empty() && flat_routes[2].constraints.is_empty(), "{:#?}", flat_routes[2]);
}

#[test]
fn neighboring_scope_forms_behave_as_before() {
    // Unconstrained scope.
    let plain = flat("  scope \"plain\" do\n    get \":id/status\", to: \"pages#show\"\n  end\n");
    assert_eq!(plain.len(), 1);
    assert!(plain[0].constraints.is_empty() && plain[0].int_params.is_empty(), "{plain:#?}");

    // Request-only constraints hash, lambda, object, and non-hash Regexp: guarded, no segment constraints.
    for body in [
        "  scope constraints: { host: \"example.test\", subdomain: \"api\" } do\n    get \":id/status\", to: \"pages#show\"\n  end\n",
        "  scope constraints: ->(req) { req.subdomain == \"admin\" } do\n    get \":id/status\", to: \"pages#show\"\n  end\n",
        "  scope constraints: ApiGuard.new do\n    get \":id/status\", to: \"pages#show\"\n  end\n",
        "  scope constraints: /not_a_hash/ do\n    get \":id/status\", to: \"pages#show\"\n  end\n",
    ] {
        let mut app = App::default();
        app.routes = ingest(body).expect("guarded scope ingests");
        assert!(flatten_routes(&app).is_empty(), "guarded route waits for its guard: {body}");
        let helpers = flatten_routes_for_helpers(&app);
        assert_eq!(helpers.len(), 1, "{body}");
        assert!(helpers[0].constraints.is_empty() && helpers[0].int_params.is_empty(), "{helpers:#?}");
        assert_eq!(
            roundhouse::lower::route_guards::route_guard_gaps_for_target(&app, BuildTarget::Rust).len(),
            1,
            "non-Ruby target refuses the guarded scope: {body}"
        );
    }

    // `format: true` stays on `note_required_format`, and bare `format: /json/` is left alone.
    let mut format_true_app = App::default();
    format_true_app.routes = ingest("  scope format: true do\n    get \"report\", to: \"pages#show\"\n  end\n").expect("format: true");
    let helper_routes = flatten_routes_for_helpers(&format_true_app);
    assert_eq!(helper_routes.len(), 1);
    assert!(helper_routes[0].format_required, "{helper_routes:#?}");
    assert!(helper_routes[0].seg_patterns.is_empty(), "{helper_routes:#?}");

    let format_regex = flat("  scope format: /json/ do\n    get \"report\", to: \"pages#show\"\n  end\n");
    assert_eq!(format_regex.len(), 1);
    assert!(format_regex[0].seg_patterns.is_empty(), "{format_regex:#?}");

    // Mixed request key + segment key: guarded AND carries the segment constraint.
    let mut mixed_app = App::default();
    mixed_app.routes = ingest(
        "  scope \"rooms/:room_id\", constraints: { host: /example\\.test/, room_id: /room_\\d+/ } do\n    get \"status\", to: \"pages#show\"\n  end\n",
    )
    .expect("mixed scope");
    let guarded = roundhouse::lower::routes::flatten_routes_asking_guards(&mixed_app);
    assert_eq!(guarded.len(), 1, "{guarded:#?}");
    assert_eq!(guarded[0].1.len(), 1, "host guard preserved: {guarded:#?}");
    assert_eq!(
        guarded[0].0.constraints,
        vec![("room_id".to_string(), "room_\\d+".to_string())],
        "segment constraint also carried: {guarded:#?}"
    );
}

/// Never reject a program main accepts: a scope requirement the shared reader
/// cannot express (`/i`, `/x`, `/m`, an unfolded constant, a dotted string) is
/// dropped as main drops it. A descendant route with its own supported
/// `constraints:` keeps that constraint and matches Rails 8.1.4; an inner
/// unsupported override shadows an outer scope constraint instead of leaking
/// the outer one.
#[test]
fn unsupported_scope_requirements_are_dropped_like_main() {
    // CodeRabbit major: outer scope carries `/unused/i`, child overrides with `/\d+/`.
    let child_override_routes = r#"Rails.application.routes.draw do
  scope ":id", constraints: { id: /unused/i } do
    get "live", to: "rooms#live", constraints: { id: /\d+/ }
  end
end
"#;
    assert_ruby_and_rails_match(
        child_override_routes,
        &[("/123/live", "200|live:123"), ("/abc/live", "404|")],
        false,
    );

    // Every unexpressible scope requirement ingests cleanly with no constraint (matching main).
    for body in [
        "  scope \"rooms/:room_id\", constraints: { room_id: /room_\\d+/i } do\n    get \"status\", to: \"pages#show\"\n  end\n",
        "  scope \"rooms/:room_id\", constraints: { room_id: /room_\\d+/x } do\n    get \"status\", to: \"pages#show\"\n  end\n",
        "  scope \"rooms/:room_id\", constraints: { room_id: /room_\\d+/m } do\n    get \"status\", to: \"pages#show\"\n  end\n",
        "  scope \"(:locale)\", locale: /en|fr/i do\n    get \"status\", to: \"pages#show\"\n  end\n",
        "  scope \"rooms/:room_id\", constraints: { room_id: UNKNOWN_PATTERN } do\n    get \"status\", to: \"pages#show\"\n  end\n",
        "  scope \"rooms/:room_id\", constraints: { room_id: \"a.b\" } do\n    get \"status\", to: \"pages#show\"\n  end\n",
        // Unsupported inner / bare override shadows an outer supported constraint rather than leaking it.
        "  scope \":id\", constraints: { id: /\\d+/ }, id: /unused/i do\n    get \"live\", to: \"pages#show\"\n  end\n",
        "  scope \":id\", constraints: { id: /\\d+/ } do\n    scope constraints: { id: /unused/i } do\n      get \"live\", to: \"pages#show\"\n    end\n  end\n",
        "  scope \":id\", id: /\\d+/ do\n    scope id: /unused/i do\n      get \"live\", to: \"pages#show\"\n    end\n  end\n",
    ] {
        let routes = flat(body);
        assert!(!routes.is_empty(), "{body}");
        assert!(
            routes.iter().all(|r| r.constraints.is_empty() && r.int_params.is_empty()),
            "unsupported scope requirement must drop cleanly like main: {body}\n{routes:#?}"
        );
    }

    // Dropping one unsupported entry on a scope still keeps supported sibling entries on the same scope.
    let partial = flat(
        "  scope \":id/:tag\", constraints: { id: /unused/i, tag: /[a-z]+/ } do\n    get \"show\", to: \"pages#show\"\n  end\n",
    );
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].constraints, vec![("tag".to_string(), "[a-z]+".to_string())]);
    assert!(partial[0].int_params.is_empty());
}

/// CodeRabbit minor: a route that names its own bare Regexp option for a
/// segment the scope constrains (`get "live", id: /[a-z]+/`) does not inherit
/// the scope's requirement for that segment — it keeps main's exact output,
/// while sibling routes without an override still enforce the scope's constraint
/// as Rails 8.1.4 does.
#[test]
fn route_local_bare_regex_keeps_main_output_instead_of_inheriting_scope() {
    let routes = r#"Rails.application.routes.draw do
  scope ":id", id: /\d+/ do
    get "live", to: "rooms#live", id: /[a-z]+/
    get "other", to: "rooms#live"
  end

  scope "h/:id", constraints: { id: /\d+/ } do
    get "live", to: "rooms#live", id: /[a-z]+/
    get "other", to: "rooms#live"
  end
end
"#;
    // The two overriding routes emit no constraint (matching main), while the
    // two non-overriding siblings enforce `/\d+/` (matching Rails 8.1.4).
    let flat_routes = flat(
        "  scope \":id\", id: /\\d+/ do\n    get \"live\", to: \"rooms#live\", id: /[a-z]+/\n    get \"other\", to: \"rooms#live\"\n  end\n  scope \"h/:id\", constraints: { id: /\\d+/ } do\n    get \"live\", to: \"rooms#live\", id: /[a-z]+/\n    get \"other\", to: \"rooms#live\"\n  end\n  scope \"res/:id\", constraints: { id: /\\d+/ } do\n    resources :tickets, only: [:show] do\n      member { get :ping, to: \"rooms#live\", id: /[a-z]+/ }\n    end\n  end\n  scope constraints: { format: /xml/ } do\n    get \"report\", to: \"rooms#export\", format: /json/\n  end\n",
    );
    for (path, want_int) in [
        ("/:id/live", false),
        ("/:id/other", true),
        ("/h/:id/live", false),
        ("/h/:id/other", true),
        ("/res/:id/tickets/:id/ping", false),
        ("/res/:id/tickets/:id", false),
    ] {
        let route = flat_routes.iter().find(|r| r.path == path).unwrap_or_else(|| panic!("missing {path}: {flat_routes:#?}"));
        assert_eq!(route.int_params == vec!["id".to_string()], want_int, "{path}: {route:#?}");
        assert!(route.constraints.is_empty(), "{path}: {route:#?}");
    }
    let report = flat_routes.iter().find(|r| r.path == "/report").expect("missing /report");
    assert!(report.seg_patterns.iter().any(|(name, _)| name == "format"), "the scope's format constraint holds over the route's own: {report:#?}");

    // On the emitted Ruby app: overriding routes keep main's answers (200 for both `/abc/` and `/123/`),
    // and non-overriding siblings match Rails 8.1.4 (200 for `/123/`, 404 for `/abc/`).
    let emitted_cases: &[(&str, &str)] = &[
        ("/abc/live", "200|live:abc"),
        ("/123/live", "200|live:123"),
        ("/123/other", "200|live:123"),
        ("/abc/other", "404|"),
        ("/h/abc/live", "200|live:abc"),
        ("/h/123/live", "200|live:123"),
        ("/h/123/other", "200|live:123"),
        ("/h/abc/other", "404|"),
    ];
    let assertions = assertions_for(emitted_cases);
    let script = format!(
        r#"require "stringio"
def req(path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER)
        .write("app/controllers/tickets_controller.rb", TICKETS_CONTROLLER)
        .write("config/routes.rb", routes)
        .run_ruby(&script)
        .assert_passes();

    // Rails 8.1.4 agrees on every constrained sibling route (and answers 200 for `/abc/live`).
    assert_ruby_and_rails_match(
        routes,
        &[
            ("/abc/live", "200|live:abc"),
            ("/123/other", "200|live:123"),
            ("/abc/other", "404|"),
            ("/h/abc/live", "200|live:abc"),
            ("/h/123/other", "200|live:123"),
            ("/h/abc/other", "404|"),
        ],
        true,
    );
}

/// A route-local option of any kind (literal default, bare Regexp, or
/// non-literal expression) keeps main's handling for that key, while an
/// enclosing `constraints(...) do` block still applies via main's existing
/// merge (matching Rails 8.1.4 on `default_locale` and `fallback`).
#[test]
fn route_local_default_replaces_bare_scope_and_keeps_hash_constraints() {
    let routes = r#"Rails.application.routes.draw do
  scope "(:locale)", locale: /en|fr/ do
    get "status", to: "rooms#localized", locale: "en"
  end

  constraints(id: /[a-z]+/) do
    scope "fallback/:id", id: /\d+/ do
      get "show", to: "rooms#live", id: "latest"
    end
  end
end
"#;
    assert_ruby_and_rails_match(
        routes,
        &[
            // default_locale: literal default replaces bare /en|fr/.
            ("/de/status", "200|loc:de"),
            ("/en/status", "200|loc:en"),
            ("/status", "200|loc:en"),
            // fallback: literal default replaces bare /\d+/, so enclosing constraints(/[a-z]+/) applies.
            ("/fallback/alice/show", "200|live:alice"),
            ("/fallback/42/show", "404|"),
        ],
        false,
    );

    // Under the narrowed rule, a route naming `id:` (even a literal default) or a nested
    // scope naming `id:` keeps main's unconstrained output for `id`.
    let inner_flat = flat(
        "  scope \"hash_default/:id\", constraints: { id: /\\d+/ } do\n    get \"read\", to: \"rooms#live\", id: \"latest\"\n  end\n  scope \"inner_bare/:id\", id: /\\d+/ do\n    scope id: \"latest\" do\n      get \"show\", to: \"rooms#live\"\n    end\n  end\n  scope \"inner_hash/:id\", constraints: { id: /[a-z]+/ } do\n    scope id: \"latest\" do\n      get \"show\", to: \"rooms#live\"\n    end\n  end\n",
    );
    assert_eq!(inner_flat.len(), 3, "{inner_flat:#?}");
    assert!(
        inner_flat.iter().all(|r| r.int_params.is_empty() && r.constraints.is_empty()),
        "route-local option and shadowing inner scope keep main output: {inner_flat:#?}"
    );

    // Non-literal route option (constant/expression) also drops the scope's bare requirement, matching main.
    let expr_flat = flat(
        "  scope \"expr/:id\", id: /\\d+/ do\n    get \"live\", to: \"rooms#live\", id: SLUG_RX\n  end\n  scope \"inner_expr/:id\", id: /\\d+/ do\n    scope id: SLUG_RX do\n      get \"live\", to: \"rooms#live\"\n    end\n  end\n",
    );
    assert_eq!(expr_flat.len(), 2, "{expr_flat:#?}");
    assert!(
        expr_flat.iter().all(|r| r.int_params.is_empty() && r.constraints.is_empty()),
        "non-literal bare override must drop scope constraint: {expr_flat:#?}"
    );
}

/// A scope requirement the route matcher cannot compile unconditionally
/// (negative lookahead, path-dependent `/.+/`) is dropped like main so a
/// program main builds never stops; meanwhile an enclosing `constraints(...) do`
/// block with a lookahead keeps its existing refusal when the route replaces
/// the scope's bare option with a literal default.
#[test]
fn uncompilable_scope_regex_drops_like_main_and_admitted_refusal_stays() {
    // 1. Lookahead on `scope constraints:` drops cleanly like main (no refusal; exit 0).
    let lookahead_routes = r#"Rails.application.routes.draw do
  scope "authors/:slug", constraints: { slug: /(?!new\b)[a-z]+/ } do
    get "", to: "rooms#author"
  end
  scope "span/:id", constraints: { id: /.+/ } do
    get "tail", to: "rooms#live"
  end
end
"#;
    let lookahead_cases: &[(&str, &str)] = &[
        ("/authors/alice", "200|author:alice"),
        ("/authors/new", "200|author:new"),
        ("/span/42/tail", "200|live:42"),
    ];
    let assertions = assertions_for(lookahead_cases);
    let script = format!(
        r#"require "stringio"
def req(path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER)
        .write("config/routes.rb", lookahead_routes)
        .run_ruby(&script)
        .assert_passes();
    // Rails 8.1.4 agrees on `/authors/alice` and `/span/42/tail`.
    assert_ruby_and_rails_match(
        lookahead_routes,
        &[("/authors/alice", "200|author:alice"), ("/span/42/tail", "200|live:42")],
        true,
    );

    // 2. Shadowed lookahead on a bare scope option (route supplies literal default):
    //    both Rails 8.1.4 and emitted Ruby serve both URLs cleanly with exit 0.
    let shadowed_routes = r#"Rails.application.routes.draw do
  scope "authors/:slug", slug: /(?!new\b)[a-z]+/ do
    get "show", to: "rooms#author", slug: "latest"
  end
end
"#;
    assert_ruby_and_rails_match(
        shadowed_routes,
        &[("/authors/alice/show", "200|author:alice"), ("/authors/new/show", "200|author:new")],
        false,
    );

    // 3. Admitted refusal: enclosing `constraints(slug: /(?!new\b)[a-z]+/)` still applies
    //    after `slug: "latest"` replaces the scope's bare `slug: /\d+/`, so normal Ruby
    //    emission refuses `GET /authors/:slug/show` exactly as main does.
    let admitted_routes = r#"Rails.application.routes.draw do
  constraints(slug: /(?!new\b)[a-z]+/) do
    scope "authors/:slug", slug: /\d+/ do
      get "show", to: "rooms#author", slug: "latest"
    end
  end
end
"#;
    let mut app = App::default();
    let (res, _) = prism::scope(|| ingest_routes(admitted_routes.as_bytes(), "config/routes.rb"));
    app.routes = res.expect("admitted routes ingest");
    let helper_routes = flatten_routes_for_helpers(&app);
    assert_eq!(helper_routes.len(), 1, "{helper_routes:#?}");
    assert_eq!(
        helper_routes[0].refused,
        Some(("slug".to_string(), "(?!new\\b)[a-z]+".to_string())),
        "enclosing lookahead refusal must stay active: {helper_routes:#?}"
    );
    let work = scratch::dir("routes-scope-admitted-cli");
    let src = work.join("app");
    let out = work.join("out");
    for (path, content) in [
        ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n"),
        ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n"),
        ("app/controllers/rooms_controller.rb", ROOMS_CONTROLLER),
        ("config/routes.rb", admitted_routes),
    ] {
        std::fs::create_dir_all(src.join(path).parent().unwrap()).unwrap();
        std::fs::write(src.join(path), content).unwrap();
    }
    let cli = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
        .args(["--target", "ruby", "-o"])
        .arg(&out)
        .arg(&src)
        .output()
        .expect("run roundhouse");
    let stderr = String::from_utf8_lossy(&cli.stderr);
    cleanup_scratch(&work);
    assert!(!cli.status.success(), "expected refusal exit 1, got success\n{stderr}");
    assert!(
        stderr.contains("GET /authors/:slug/show is not dispatched"),
        "expected main's refusal diagnostic, got:\n{stderr}"
    );
}

/// Futamura (`--target futamura`) matches Rails 8.1.4 and main on both the
/// `admitted` (refused route stays on Rails) and `fallback` (enclosing hash
/// replaces bare option when route sets a literal default) review programs:
/// `/authors/42/show` and `/fallback/42/show` both return 404.
#[test]
fn futamura_matches_rails_and_main_on_admitted_and_fallback() {
    let oracle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/rails_oracle.rb");
    let probe_script = format!(
        r#"require {oracle:?}
unless defined?(Ruby::Box) && Ruby::Box.enabled?
  warn "skipping Futamura control: Ruby::Box (RUBY_BOX=1) is required"
  exit 77
end
unless RailsOracle.available?("railties", "actionpack", "activerecord", sqlite3: ">= 2.9")
  warn "skipping Futamura control: #{{RailsOracle.label}} with railties, actionpack, activerecord, and sqlite3 >= 2.9 is required"
  exit 77
end"#
    );
    let probe = match Command::new("ruby")
        .env("RUBY_BOX", "1")
        .args(["-e", &probe_script])
        .output()
    {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            prerequisite::missing("ruby executable on PATH is required for Futamura Rails control");
            return;
        }
        Err(e) => panic!("failed to launch ruby for Futamura probe: {e}"),
    };
    if probe.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&probe.stderr).trim());
        return;
    }

    let cases: &[(&str, &str, bool, &[(&str, &str)])] = &[
        (
            "admitted",
            r#"Rails.application.routes.draw do
  constraints(slug: /(?!new\b)[a-z]+/) do
    scope "authors/:slug", slug: /\d+/ do
      get "show", to: "pages#show", slug: "latest"
    end
  end
end
"#,
            false,
            &[
                ("/authors/42/show", "404|"),
                ("/authors/alice/show", "200|page"),
                ("/authors/new/show", "404|"),
            ],
        ),
        (
            "fallback",
            r#"Rails.application.routes.draw do
  constraints(id: /[a-z]+/) do
    scope "fallback/:id", id: /\d+/ do
      get "show", to: "pages#show", id: "latest"
    end
  end
end
"#,
            true,
            &[
                ("/fallback/42/show", "404|"),
                ("/fallback/alice/show", "200|page"),
            ],
        ),
        (
            "scoped_room",
            r#"Rails.application.routes.draw do
  scope "rooms/:room_id", constraints: { room_id: /room_[a-z0-9]+/ } do
    get "status", to: "pages#show"
  end
end
"#,
            true,
            &[
                ("/rooms/other/status", "404|"),
                ("/rooms/room_1/status", "200|page"),
            ],
        ),
    ];

    let work = scratch::dir("routes-scope-futamura");
    for (name, routes, expect_lowered, requests) in cases {
        let src = work.join(format!("app_{name}"));
        let out = work.join(format!("out_{name}"));
        for (path, content) in [
            ("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n"),
            ("config/database.yml", "test:\n  adapter: sqlite3\n  database: \":memory:\"\n"),
            ("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n"),
            ("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show = render(plain: \"page\")\nend\n"),
            ("config/routes.rb", *routes),
        ] {
            std::fs::create_dir_all(src.join(path).parent().unwrap()).unwrap();
            std::fs::write(src.join(path), content).unwrap();
        }
        let emit = Command::new(env!("CARGO_BIN_EXE_roundhouse"))
            .args(["--target", "futamura", "-o"])
            .arg(&out)
            .arg(&src)
            .output()
            .expect("run roundhouse --target futamura");
        assert!(
            emit.status.success(),
            "futamura emit failed for {name}:\n{}",
            String::from_utf8_lossy(&emit.stderr)
        );
        let has_init = out.join("config/initializers/futamura_routes.rb").exists();
        assert_eq!(
            has_init, *expect_lowered,
            "{name}: futamura_routes.rb existence mismatch (got {has_init}, want {expect_lowered})"
        );
        let assertions = assertions_for(requests);
        let run_app = |root: &std::path::Path, check_stats: bool| {
            let stats_check = if check_stats {
                "raise \"expected lowered dispatch, got #{Futamura::WholeRoute.stats.inspect}\" unless Futamura::WholeRoute.stats[\"lowered\"].to_i == 1 && Futamura::WholeRoute.stats[\"fallback 404\"].to_i == 1\n"
            } else {
                ""
            };
            let runner = format!(
                r##"ENV["RAILS_ENV"] = "test"
require {oracle:?}
RailsOracle.activate("railties", "actionpack", "activerecord", sqlite3: ">= 2.9")
puts "oracle=#{{RailsOracle.label}}"
require "rails"
require "action_controller/railtie"
require "active_record/railtie"
require "rack/mock"
class FutamuraScopeApp < Rails::Application
  config.load_defaults 8.1
  config.eager_load = false
  config.logger = Logger.new(File::NULL)
  config.secret_key_base = "futamura-scope-check"
  config.hosts << "example.org"
  config.consider_all_requests_local = false
  config.action_dispatch.show_exceptions = :all
end
FutamuraScopeApp.config.root = {root:?}
FutamuraScopeApp.initialize!
def req(path)
  status, _headers, body = Rails.application.call(
    Rack::MockRequest.env_for("http://example.org" + path, "HTTP_HOST" => "example.org")
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  body.close if body.respond_to?(:close)
  status.to_s + "|" + text
end
{assertions}{stats_check}puts "FUTAMURA OK"
"##,
                root = root.to_str().unwrap(),
            );
            let run = Command::new("ruby")
                .env("RUBY_BOX", "1")
                .env_remove("FUTAMURA_WHOLE_ROUTE")
                .args(["-e", &runner])
                .output()
                .expect("run futamura ruby");
            let stdout = String::from_utf8_lossy(&run.stdout);
            let stderr = String::from_utf8_lossy(&run.stderr);
            let oracle_label = stdout
                .lines()
                .find_map(|line| line.strip_prefix("oracle="))
                .unwrap_or("configured Rails oracle");
            assert!(
                run.status.success() && stdout.contains("FUTAMURA OK"),
                "futamura {name} failed on {} ({oracle_label})\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}",
                root.display()
            );
        };
        // Control on the original source app, then lowered check on the Futamura tree.
        run_app(&src, false);
        run_app(&out, *expect_lowered);
    }
    cleanup_scratch(&work);
}

/// `options` routes (declared with `anchor: false` in Rails) and `head` routes
/// keep main's handling inside a constrained scope, while `get` and `match`
/// (including `match ..., via: :options`) enforce the scope requirement;
/// nested `scope` + `constraints(...) do` also dispatches as in Rails.
#[test]
fn options_keeps_main_handling_while_match_and_scoped_blocks_match_rails() {
    let routes = r#"Rails.application.routes.draw do
  scope "assets", constraints: { version: /\d+/ } do
    get ":version", to: "pages#show"
    options ":version", to: "pages#show"
  end

  scope "match", constraints: { version: /\d+/ } do
    match ":version", to: "pages#show", via: :options
  end

  scope "teams/:team", team: /[A-Z]+/ do
    constraints(zone: /[a-z]+/) do
      get ":zone/read", to: "pages#show", as: :team_zone
    end
  end
end
"#;
    let cases: &[(&str, &str, &str)] = &[
        ("OPTIONS", "/assets/42-beta", "200|page"),
        ("OPTIONS", "/assets/42", "200|page"),
        ("GET", "/assets/42-beta", "404|"),
        ("GET", "/assets/42", "200|page"),
        ("OPTIONS", "/match/42-beta", "404|"),
        ("OPTIONS", "/match/42", "200|page"),
        ("GET", "/teams/UK/east/read", "200|page"),
        ("GET", "/teams/uk/east/read", "404|"),
        ("GET", "/teams/UK/42/read", "404|"),
    ];
    let assertions: String = cases
        .iter()
        .map(|(verb, path, want)| {
            format!("got = req({verb:?}, {path:?}); raise \"{verb} {path}: got #{{got.inspect}}, want #{{{want:?}.inspect}}\" unless got == {want:?}\n")
        })
        .collect();
    let oracle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/support/rails_oracle.rb");
    let rails_script = format!(
        r##"require {oracle:?}
unless RailsOracle.available?("railties", "actionpack")
  warn "skipping Rails control: #{{RailsOracle.label}} with railties and actionpack is required"
  exit 77
end
RailsOracle.activate("railties", "actionpack")
puts "oracle=#{{RailsOracle.label}}"
require "rails"
require "action_controller/railtie"
require "rack/mock"
class OptionsScopeOracleApp < Rails::Application
  config.load_defaults 8.1
  config.eager_load = false
  config.secret_key_base = "options-scope-oracle"
  config.logger = Logger.new(File::NULL)
end
OptionsScopeOracleApp.initialize!
class ApplicationController < ActionController::API; end
class PagesController < ApplicationController
  def show = render(plain: "page")
end
{routes}
routes = Rails.application.routes
define_method(:req) do |verb, path|
  status, _headers, body = routes.call(Rack::MockRequest.env_for(path, method: verb))
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "Rails agrees"
"##
    );
    match Command::new("ruby").args(["-e", &rails_script]).output() {
        Ok(output) if output.status.code() == Some(77) => {
            prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let label = stdout.lines().find_map(|l| l.strip_prefix("oracle=")).unwrap_or("configured Rails oracle");
            assert!(output.status.success() && stdout.contains("Rails agrees"), "{label} disagreed\n{stdout}\n{stderr}");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            prerequisite::missing("ruby executable on PATH is required for Rails oracle control");
        }
        Err(e) => panic!("failed to launch ruby: {e}"),
    }

    let script = format!(
        r#"require "stringio"
def req(verb, path)
  status, _headers, body = Main.run_rack(
    "REQUEST_METHOD" => verb,
    "PATH_INFO" => path,
    "QUERY_STRING" => "",
    "rack.input" => StringIO.new(""),
  )
  return "404|" if status == 404
  text = +""
  body.each {{ |part| text << part }}
  status.to_s + "|" + text
end
{assertions}puts "ALL OK"
"#
    );
    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/pages_controller.rb", "class PagesController < ApplicationController\n  def show = render(plain: \"page\")\nend\n")
        .write("config/routes.rb", routes)
        .run_ruby(&script)
        .assert_passes();

    // `head` inside a constrained scope also keeps main's unconstrained output.
    let head_routes = flat("  scope \"assets\", constraints: { version: /\\d+/ } do\n    head \":version\", to: \"pages#show\"\n  end\n");
    assert_eq!(head_routes.len(), 1);
    assert!(head_routes[0].int_params.is_empty() && head_routes[0].constraints.is_empty(), "{head_routes:#?}");
}

/// Keys reserved by the router or route lowering (`format_suffix`, etc.) and
/// scopes with repeated keywords (such as duplicate `constraints:` hashes) keep
/// main's handling so they never diverge from Rails and main.
#[test]
fn internal_router_keys_and_duplicate_scope_keywords_keep_main_handling() {
    let routes = r#"Rails.application.routes.draw do
  scope "reports/:format_suffix", format_suffix: /summary/ do
    get "", to: "rooms#page"
  end

  scope "reports_h/:format_suffix", constraints: { format_suffix: /summary/ } do
    get "", to: "rooms#page"
  end

  scope "rooms/:id/:tag", constraints: { id: /\d+/ }, constraints: { tag: /[a-z]+/ } do
    get "read", to: "rooms#page"
  end

  scope "outer/:outer_id", constraints: { outer_id: /\d+/ } do
    scope "dup/:id/:tag", constraints: { id: /\d+/ }, constraints: { tag: /[a-z]+/ } do
      get "read", to: "rooms#page"
    end
    get "keep", to: "rooms#page"
  end
end
"#;
    assert_ruby_and_rails_match(
        routes,
        &[
            ("/reports/summary.json", "200|page"),
            ("/reports/summary", "200|page"),
            ("/reports_h/summary.json", "200|page"),
            ("/rooms/abc/blue/read", "200|page"),
            ("/rooms/12/blue/read", "200|page"),
            ("/outer/12/dup/abc/blue/read", "200|page"),
            ("/outer/12/keep", "200|page"),
            ("/outer/abc/keep", "404|"),
        ],
        false,
    );

    // Every masked route carries zero constraints (including outer constraints under repeated keywords),
    // while sibling routes outside the repeated-keyword scope retain outer constraints.
    let flat_routes = flat(
        "  scope \"reports/:format_suffix\", format_suffix: /summary/ do\n    get \"\", to: \"rooms#page\"\n  end\n  scope \"reports_h/:format_suffix\", constraints: { format_suffix: /summary/ } do\n    get \"\", to: \"rooms#page\"\n  end\n  scope \"rooms/:id/:tag\", constraints: { id: /\\d+/ }, constraints: { tag: /[a-z]+/ } do\n    get \"read\", to: \"rooms#page\"\n  end\n  scope \"outer/:outer_id\", constraints: { outer_id: /\\d+/ } do\n    scope \"dup/:id/:tag\", constraints: { id: /\\d+/ }, constraints: { tag: /[a-z]+/ } do\n      get \"read\", to: \"rooms#page\"\n    end\n    scope path: \"a\", path: \"b\" do\n      get \"dup_path\", to: \"rooms#page\"\n    end\n    get \"keep\", to: \"rooms#page\"\n  end\n",
    );
    let find = |path: &str| {
        flat_routes
            .iter()
            .find(|r| r.path == path)
            .unwrap_or_else(|| panic!("missing {path}: {flat_routes:#?}"))
    };
    for path in [
        "/reports/:format_suffix",
        "/reports_h/:format_suffix",
        "/rooms/:id/:tag/read",
        "/outer/:outer_id/dup/:id/:tag/read",
        "/outer/:outer_id/b/dup_path",
    ] {
        let r = find(path);
        assert!(
            r.int_params.is_empty() && r.constraints.is_empty() && r.seg_patterns.is_empty(),
            "{path} must keep main's unconstrained output: {r:#?}"
        );
    }
    let keep = find("/outer/:outer_id/keep");
    assert_eq!(keep.int_params, vec!["outer_id".to_string()], "{keep:#?}");
}
