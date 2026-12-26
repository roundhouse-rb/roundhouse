//! `redirect_to action: :enter, code: "a b"` answers the route Rails'
//! `url_for` generates for the Hash: the request's controller, action and
//! path parameters stand for what it leaves out, and the keys no segment
//! takes are the query. The Hash reached a runtime that takes a path, so the
//! action raised (lobsters' `GET /signup` with open sign-ups, and a profile
//! asked for by its name in another case). It still does where more than the
//! routes' paths decides: a default, a requirement, a `(.:part)`, the app's
//! own `default_url_options`.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::emit_and_run;

const ROUTES: &str = r#"  get "/gates", to: "gates#list"
  get "/gates/enter/:code", to: "gates#enter"
  post "/gates/open", to: "gates#open"
  get "/go/:to", to: "gates#go"
  get "/go/:to/note", to: "gates#note"
  get "/shelf", to: "gates#shelf"
  get "/shelf/:to", to: "gates#shelf"
  get "/log/:to(/page/:page)", to: "gates#log"
  get "/doors", to: "gates#index"
  get "/turn/by/:way", to: "gates#turn"
  get "/turn/:id", to: "gates#turn"
  get "/files/*rest", to: "gates#file"
  get "/dl/:name.:ext", to: "gates#download"
  get "/notes(/:major(.:minor))", to: "gates#notes"
  get "/weeks", to: "gates#weeks"
  get "/weeks/:length", to: "gates#weeks"
  get "/top", to: "gates#top", length: "week"
  get "/ranked/top", to: "gates#ranked", sort: "top"
  get "/ranked/new", to: "gates#ranked", sort: "new"
  get "/numbered/:id", to: "gates#numbered", constraints: { id: /\d+/ }
  get "/articles", to: "articles#index"
  get "/articles/:id", to: "articles#show"
  namespace :admin do
    get "/desk/:to", to: "desks#go"
    get "/desk", to: "desks#index"
    get "/reports", to: "reports#index"
  end
"#;

const LAST: &str = r#"  get "/*rest", to: "gates#rest"
"#;

const GATES: &str = r#"class GatesController < ApplicationController
  before_action(only: :enter) { redirect_to action: :list if params[:code] == "shut" }

  def go
    case params[:to]
    when "enter" then redirect_to action: :enter, code: "a b/c"
    when "query" then redirect_to({ action: "list", page: 2, from: "gate" }, status: :see_other)
    when "moved" then redirect_to action: :list, status: :moved_permanently
    when "nothing" then redirect_to action: :list, page: nil
    when "none" then redirect_to action: nil
    when "index" then redirect_to controller: "articles"
    when "elsewhere" then redirect_to controller: :articles, action: :show, id: 5
    when "record" then redirect_to controller: :articles, action: :show, id: Article.new(id: 7), by: Article.new(id: 8)
    when "anchor" then redirect_to action: :list, page: 1, anchor: "top/a b?"
    when "posted" then redirect_to action: :open
    when "recall" then redirect_to action: :note
    when "shelf" then redirect_to action: :shelf
    when "file" then redirect_to action: :file, rest: "a b/c"
    when "download" then redirect_to action: :download, name: "a b", ext: "pdf"
    when "notes" then redirect_to action: :notes, major: 4, minor: 2
    when "outside" then redirect_to({ action: :rest, rest: "/example.org/x" }, allow_other_host: true)
    when "empty" then redirect_to action: :file, rest: ""
    when "ranked" then redirect_to action: :ranked, sort: "new"
    when "numbered" then redirect_to action: :numbered, id: 5
    when "named"
      action_name = "list"
      redirect_to to: action_name
    when "same"
      render plain: "same"
    else
      redirect_to to: params[:to].downcase
    end
  end

  def log
    redirect_to to: "next"
  end

  def turn
    if params[:id] == "7" then redirect_to way: "left" else redirect_to action: :list end
  end

  def top
    redirect_to action: :weeks
  end

  def weeks
    render plain: params[:length].to_s
  end

  def index
    render plain: "index"
  end

  def file
    render plain: params[:rest]
  end

  def download
    render plain: params[:ext]
  end

  def notes
    render plain: "notes"
  end

  def ranked
    render plain: params[:sort]
  end

  def numbered
    render plain: params[:id]
  end

  def rest
    render plain: params[:rest]
  end

  def open
    render plain: "open"
  end

  def shelf
    render plain: "shelf"
  end

  def note
    render plain: "note"
  end

  def list
    render plain: "list"
  end

  def enter
    render plain: params[:code]
  end
end
"#;

const DESKS: &str = r#"class Admin::DesksController < ApplicationController
  def go
    case params[:to]
    when "home" then redirect_to action: :index
    when "beside" then redirect_to controller: "reports", action: :index
    when "rooted" then redirect_to controller: "/articles", action: :index
    else redirect_to controller: "admin/reports"
    end
  end

  def index
    render plain: "desk"
  end
end
"#;

const PATHS: &str = "/go/enter /go/query /go/moved /go/nothing /go/none /go/index /go/elsewhere /go/record /go/anchor /go/posted /go/recall /go/shelf /go/file /go/SAME /log/last/page/3 /turn/7 /turn/8 /go/download /go/outside /go/named /gates/enter/shut /admin/desk/home /admin/desk/beside /admin/desk/rooted /admin/desk/whole";

/// What Rails answers (`rails_answers_the_redirects_so`).
const EXPECTED: &str = "302 host/gates/enter/a%20b%2Fc
303 host/gates?from=gate&page=2
301 host/gates
302 host/gates
302 host/doors
302 host/articles
302 host/articles/5
302 host/articles/7?by=8
302 host/gates?page=1#top/a%20b?
302 host/gates/open
302 host/go/recall/note
302 host/shelf/shelf
302 host/files/a%20b/c
302 host/go/same
302 host/log/next
302 host/turn/by/left?id=7
302 host/gates
302 host/dl/a%20b.pdf
302 host//example.org/x
302 host/go/list
302 host/gates
302 host/admin/desk
302 host/admin/reports
302 host/articles
302 host/admin/reports
";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", &format!("{ROUTES}  root \"articles#index\"\n{LAST}"))
        .write("app/controllers/gates_controller.rb", GATES)
        .write("app/controllers/admin/desks_controller.rb", DESKS)
        .write("app/controllers/admin/reports_controller.rb", "class Admin::ReportsController < ApplicationController\n  def index\n    render plain: \"reports\"\n  end\nend\n")
}

/// `answer(path)`: the status and the location, a raising action's as the server's 500.
const ANSWER: &str = r##"def answer(path, more = {})
  status, headers, _body = Main.run_rack({ "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "www.example.com", "rack.input" => StringIO.new("") }.merge(more))
  location = headers.find { |name, _| name.downcase == "location" }&.last.to_s
  "#{status} #{location.sub("http://www.example.com", "host")}"
rescue StandardError
  "500 "
end
"##;

#[test]
fn a_redirect_to_url_options_answers_their_route() {
    let run = app().run_ruby(&format!("{ANSWER}{PATHS:?}.split(\" \").each {{ |path| puts answer(path) }}\n"));
    run.assert_passes();
    assert_eq!(run.stdout, EXPECTED);
}

#[test]
fn a_redirect_its_routes_paths_do_not_decide_raises() {
    let run = app().run_ruby(&format!("{ANSWER}\"/go/ranked /go/numbered /go/notes /go/empty /top\".split(\" \").each {{ |path| puts answer(path) }}\n"));
    run.assert_passes();
    assert_eq!(run.stdout, "500 \n".repeat(5));
    for own_options in [
        "  def default_url_options\n    { locale: \"de\" }\n  end\n",
        "  def url_options\n    super.merge(locale: \"de\")\n  end\n",
        "  self.default_url_options = { locale: \"de\" }\n",
        "  default_url_options[:locale] = \"de\"\n",
        "  def default_url_options\n    if params[:to] == \"query\" then { host: \"example.com\" } else { locale: \"de\" } end\n  end\n",
        "  before_action :speak\n\n  def speak\n    default_url_options[:locale] = \"de\"\n  end\n",
        "  before_action :speak\n\n  def speak\n    default_url_options[:locale] ||= \"de\"\n  end\n",
        "  before_action :speak\n\n  def speak\n    self.default_url_options.merge!(locale: \"de\")\n  end\n",
    ] {
        let run = app()
            .edit("app/controllers/gates_controller.rb", "  def log\n", &format!("{own_options}\n  def log\n"))
            .run_ruby(&format!("{ANSWER}puts answer(\"/go/index\")\n"));
        run.assert_passes();
        assert_eq!(run.stdout, "500 \n", "{own_options}");
    }
}

/// A `default_url_options` that gives a host and nothing else, in one case or in all, is the URL's. A method that reads
/// them gives nothing.
#[test]
fn a_redirect_goes_to_the_host_its_app_gives() {
    let own_host = "  before_action :ask\n\n  def ask\n    @host = default_url_options[:host]\n  end\n\n  def default_url_options\n    if params[:to] == \"index\" then { host: \"www.example.com\", port: 3000 } else {} end\n  end\n";
    let run = app()
        .edit("app/controllers/gates_controller.rb", "  def log\n", &format!("{own_host}\n  def log\n"))
        .run_ruby(&format!("{ANSWER}puts answer(\"/go/index\"), answer(\"/go/elsewhere\")\n"));
    run.assert_passes();
    assert_eq!(run.stdout, "302 host:3000/articles\n302 host/articles/5\n");
}

/// Its fallback, one that raises here, is for a request without a referer.
#[test]
fn a_redirect_back_goes_to_the_referer() {
    let back = "redirect_back fallback_location: { action: :numbered, id: 5 }";
    let run = app()
        .edit("app/controllers/gates_controller.rb", "redirect_to to: \"next\"", back)
        .run_ruby(&format!("{ANSWER}puts answer(\"/log/last\", \"HTTP_REFERER\" => \"http://www.example.com/weeks\")\n"));
    run.assert_passes();
    assert_eq!(run.stdout, "302 host/weeks\n");
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_redirect_to_url_options_answers_their_route_on_spinel() {
    app()
        .run_spinel(
            r##"controller = GatesController.new
controller.request_method = "GET"
controller.params = { "to" => "enter" }
controller.path_parameters = { "to" => "enter" }
controller.process_action(:go)
raise "enter: #{controller.location}" unless controller.location.to_s.end_with?("/gates/enter/a%20b%2Fc")
controller = GatesController.new
controller.request_method = "GET"
controller.params = { "to" => "SAME" }
controller.path_parameters = { "to" => "SAME" }
controller.process_action(:go)
raise "same: #{controller.location}" unless controller.location.to_s.end_with?("/go/same")
"##,
        )
        .assert_passes();
}

#[test]
fn rails_answers_the_redirects_so() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("actionpack")
  warn "skipping the redirect oracle: #{{RailsOracle.label}} needs actionpack"
  exit 77
end
RailsOracle.activate("actionpack")
require "action_controller"
require "rack/mock"
ROUTES = ActionDispatch::Routing::RouteSet.new
class ApplicationController < ActionController::Base
  include ROUTES.url_helpers
end
module Admin; end
Article = Struct.new(:id) {{ def to_param = id.to_s }}
{GATES}
{DESKS}
ROUTES.draw do
{ROUTES}{LAST}end
{PATHS:?}.split(" ").each do |path|
  status, headers, _body = ROUTES.call(Rack::MockRequest.env_for("http://www.example.com#{{path}}", "rack.session" => {{}}))
  puts "#{{status}} #{{headers["location"].to_s.sub("http://www.example.com", "host")}}"
end
"##
    );
    let Some(output) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
}
