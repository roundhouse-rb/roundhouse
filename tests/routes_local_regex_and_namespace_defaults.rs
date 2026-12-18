//! Local variables bound to regex literals in route `constraints:` (and bare
//! `scope` regex options), plus literal `defaults:` on `namespace` blocks
//! (e.g. `namespace :api, defaults: { format: :json }`).

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

use std::collections::HashMap;
use std::path::PathBuf;

const SITES_CONTROLLER: &str = r#"class SitesController < ApplicationController
  def edit
    render plain: "edit:#{params[:slug]}"
  end

  def show
    render plain: "show:#{params[:slug]}:#{params[:path]}"
  end

  def helpers
    render plain: [
      api_sites_path,
      api_sites_path(format: :json),
      api_sites_path(format: :xml),
      api_site_path(slug: "demo"),
      api_site_path(slug: "demo", format: :json),
      api_site_path(slug: "demo", format: :xml),
    ].join("|")
  end
end
"#;

const API_SITES_CONTROLLER: &str = r#"class Api::SitesController < ApplicationController
  skip_forgery_protection

  def update
    respond_to do |format|
      format.json { render plain: "json:#{params[:slug]}:#{params[:format]}" }
      format.html { render plain: "html:#{params[:slug]}:#{params[:format]}" }
    end
  end

  def index
    respond_to do |format|
      format.json { render plain: "index-json:#{params[:format]}" }
      format.html { render plain: "index-html:#{params[:format]}" }
    end
  end
end
"#;

const TAGS_CONTROLLER: &str = r#"class TagsController < ApplicationController
  def show
    render plain: "tag:#{params[:id]}"
  end

  def by_code
    render plain: "code:#{params[:code]}"
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  slug_format = /[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?/
  tag_re = /[a-z]+/.freeze
  code_re = /c\d+/

  scope "sites/:slug", constraints: { slug: slug_format }, as: :site do
    get "edit", to: "sites#edit", as: :edit
  end

  scope "codes/:code", code: code_re do
    get "ping", to: "tags#by_code"
  end

  constraints(id: tag_re) do
    get "tags/:id", to: "tags#show"
  end

  namespace :api, defaults: { format: :json } do
    put "sites/:slug", to: "sites#update", constraints: { slug: slug_format }, as: :site
    get "sites", to: "sites#index", as: :sites
  end

  reassigned_re = /[a-z]+/
  constraints(id: reassigned_re) do
    reassigned_re = /[0-9]+/
    get "reassigned_tags/:id", to: "tags#show"
  end

  patterns = { "slug" => /[a-z]+/, slug: /[0-9]+/ }
  get "sym_tags/:id", to: "tags#show", constraints: { id: patterns[:slug] }
  get "str_tags/:id", to: "tags#show", constraints: { id: patterns["slug"] }

  get "helpers_probe", to: "sites#helpers"
  get ":slug(/*path)", to: "sites#show", constraints: { slug: slug_format }, format: false
end
"#;

#[test]
fn local_regex_constraints_and_namespace_defaults_dispatch_and_build_helpers() {
    let long_valid = "a".repeat(63);
    let too_long = "a".repeat(64);
    let cases = [
        ("GET", "/sites/demo/edit", "200|edit:demo"),
        ("GET", "/sites/a/edit", "200|edit:a"),
        ("GET", &format!("/sites/{long_valid}/edit"), &format!("200|edit:{long_valid}")),
        ("GET", &format!("/sites/{too_long}/edit"), &format!("200|show:sites:{too_long}/edit")),
        ("GET", "/sites/-bad/edit", "200|show:sites:-bad/edit"),
        ("GET", "/sites/bad-/edit", "200|show:sites:bad-/edit"),
        ("GET", "/sites/UPPER/edit", "200|show:sites:UPPER/edit"),
        ("GET", "/codes/c42/ping", "200|code:c42"),
        ("GET", "/codes/bad/ping", "200|show:codes:bad/ping"),
        ("GET", "/tags/ruby", "200|tag:ruby"),
        ("GET", "/tags/42", "200|show:tags:42"),
        ("GET", "/reassigned_tags/ruby", "200|tag:ruby"),
        ("GET", "/reassigned_tags/42", "404|"),
        ("GET", "/sym_tags/42", "200|tag:42"),
        ("GET", "/sym_tags/ruby", "404|"),
        ("GET", "/str_tags/ruby", "200|tag:ruby"),
        ("GET", "/str_tags/42", "404|"),
        ("PUT", "/api/sites/demo", "200|json:demo:json"),
        ("PUT", "/api/sites/demo.html", "200|html:demo:html"),
        ("PUT", "/api/sites/UPPER", "404|"),
        ("GET", "/api/sites", "200|index-json:json"),
        ("GET", "/api/sites.html", "200|index-html:html"),
        ("GET", "/demo/docs/index", "200|show:demo:docs/index"),
        ("GET", "/UPPER/docs", "404|"),
        (
            "GET",
            "/helpers_probe",
            "200|/api/sites|/api/sites|/api/sites.xml|/api/sites/demo|/api/sites/demo|/api/sites/demo.xml",
        ),
    ];
    let assertions: String = cases
        .iter()
        .map(|(verb, path, want)| {
            format!(
                "got = req({verb:?}, {path:?})\nraise \"{verb} {path}: #{{got}}\" unless got == {want:?}\n"
            )
        })
        .collect();

    emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.1].define(version: 1) do\nend\n")
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("app/controllers/sites_controller.rb", SITES_CONTROLLER)
        .write("app/controllers/api/sites_controller.rb", API_SITES_CONTROLLER)
        .write("app/controllers/tags_controller.rb", TAGS_CONTROLLER)
        .write("config/routes.rb", ROUTES)
        .run_ruby(&format!(
            r##"require "stringio"
def req(verb, path)
  result = Main.run_rack("REQUEST_METHOD" => verb, "PATH_INFO" => path, "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
  result[0] == 404 ? "404|" : result[0].to_s + "|" + result[2].join
end
{assertions}
puts "PASS"
"##
        ))
        .assert_passes();
}

#[test]
fn local_regex_with_modifiers_or_reassigned_dynamic_value_stays_refused() {
    let ingest_routes = |routes: &str| {
        let mut tree: HashMap<PathBuf, Vec<u8>> = HashMap::new();
        tree.insert("db/schema.rb".into(), b"ActiveRecord::Schema[8.1].define(version: 1) do\nend\n".to_vec());
        tree.insert(
            "app/controllers/application_controller.rb".into(),
            b"class ApplicationController < ActionController::Base\nend\n".to_vec(),
        );
        tree.insert(
            "app/controllers/sites_controller.rb".into(),
            SITES_CONTROLLER.as_bytes().to_vec(),
        );
        tree.insert("config/routes.rb".into(), routes.as_bytes().to_vec());
        roundhouse::ingest::ingest_app_from_tree(tree)
    };

    let err = ingest_routes(
        "Rails.application.routes.draw do\n  re = /[a-z]+/i\n  get \":slug\", to: \"sites#show\", constraints: { slug: re }\nend\n",
    )
    .expect_err("a /i local regex is not carried");
    assert!(err.to_string().contains("regex modifiers"), "{err}");

    let err = ingest_routes(
        "Rails.application.routes.draw do\n  re = /[a-z]+/\n  re = compute_regex\n  get \":slug\", to: \"sites#show\", constraints: { slug: re }\nend\n",
    )
    .expect_err("reassigned dynamic local is not carried");
    assert!(err.to_string().contains("is not a literal regex or a plain name"), "{err}");

    let err = ingest_routes(
        "Rails.application.routes.draw do\n  re = /[a-z]+/i\n  constraints(id: re) do\n    re = /[0-9]+/\n    get \"tags/:id\", to: \"sites#show\"\n  end\nend\n",
    )
    .expect_err("modifier error on constraints block must not be lost when body reassigns local");
    assert!(err.to_string().contains("regex modifiers"), "{err}");

    let app = ingest_routes(
        "Rails.application.routes.draw do\n  re = /[a-z]+/i\n  scope \"codes/:code\", code: re do\n    get \"ping\", to: \"sites#show\"\n  end\nend\n",
    )
    .expect("bare-key scope option refusal records a route diagnostic");
    let diags: Vec<String> = app.routes.diagnostics.iter().map(|d| d.render(&app.sources)).collect();
    assert!(
        diags.iter().any(|d| d.contains("route defaults") && d.contains("error[unsupported]")),
        "expected modifier-bearing bare-key scope local regex refused, got {diags:#?}"
    );

    let err = ingest_routes(
        "Rails.application.routes.draw do\n  patterns = { \"slug\" => /[a-z]+/ }\n  get \"tags/:id\", to: \"sites#show\", constraints: { id: patterns[:slug] }\nend\n",
    )
    .expect_err("symbol lookup against string-keyed hash must return nil and stay refused");
    assert!(err.to_string().contains("is not a literal regex or a plain name"), "{err}");

    // A Hash written after it was bound no longer answers its old value: Ruby reads the new one.
    let err = ingest_routes(
        "Rails.application.routes.draw do\n  patterns = { slug: /[a-z]+/ }\n  patterns[:slug] = /[0-9]+/\n  get \"tags/:id\", to: \"sites#show\", constraints: { id: patterns[:slug] }\nend\n",
    )
    .expect_err("a mutated hash's stale value must not reach the constraint");
    assert!(err.to_string().contains("is not a literal regex or a plain name"), "{err}");

    let app = ingest_routes(
        "Rails.application.routes.draw do\n  re = /(?!admin)[a-z]+/\n  scope \"codes/:code\", code: re do\n    get \"ping\", to: \"sites#show\"\n  end\nend\n",
    )
    .expect("unsupported-shape bare-key scope local regex records a route diagnostic");
    let diags: Vec<String> = app.routes.diagnostics.iter().map(|d| d.render(&app.sources)).collect();
    assert!(
        diags.iter().any(|d| d.contains("route defaults") && d.contains("error[unsupported]")),
        "expected lookahead bare-key scope local regex refused, got {diags:#?}"
    );
}
