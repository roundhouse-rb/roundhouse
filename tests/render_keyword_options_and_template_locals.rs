//! End-to-end tests for:
//! 1. Dynamic `render(**options)` with `json:`, `plain:`, `html:`, and `status:`
//!    forwarded to `ActionController::Base#render`.
//! 2. Non-partial template renders passing `locals: { ... }` (and templates
//!    declaring `<%# locals: (...) %>`).

use std::collections::HashMap;
use std::path::PathBuf;

use roundhouse::emit::ruby;
use roundhouse::ingest::ingest_app_from_tree;

#[test]
fn render_template_with_locals_plumbs_untyped_params_and_strips_locals_kwarg() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"sites\", force: :cascade do |t|\n    t.string \"slug\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/site.rb"),
            b"class Site < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw do\n  get \"/:slug\", to: \"static_sites#show\"\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/static_sites/restricted.html.erb"),
            b"<%# locals: (slug:, email:) -%>\n<h1>Restricted: <%= slug %></h1><p><%= email %></p>\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/static_sites_controller.rb"),
            br#"class StaticSitesController < ActionController::Base
  def show
    render template: "static_sites/restricted", layout: false, status: :forbidden,
      locals: { slug: params[:slug], email: "user@example.com" }
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);
    let emitted = ruby::emit_spinel(&app);

    let ctrl = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("static_sites_controller.rb"))
        .map(|f| f.content.as_str())
        .expect("controller rb");
    let view_rb = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("static_sites/restricted.rb"))
        .map(|f| f.content.as_str())
        .expect("view rb");
    let view_rbs = emitted
        .iter()
        .find(|f| f.path.to_string_lossy().ends_with("static_sites/restricted.rbs"))
        .map(|f| f.content.as_str())
        .expect("view rbs");

    assert!(
        !ctrl.contains("locals:"),
        "locals: kwarg must be consumed into the view call, not leaked to render:\n{ctrl}"
    );
    assert!(
        ctrl.contains("Views::StaticSites.restricted(@flash[:notice], @flash[:alert], \"user@example.com\", @params[\"slug\"])"),
        "expected sorted template locals passed to Views::StaticSites.restricted:\n{ctrl}"
    );
    assert!(
        view_rb.contains("def self.restricted(notice = nil, alert = nil, email = nil, slug = nil)"),
        "expected view method signature with trailing locals:\n{view_rb}"
    );
    assert!(
        view_rbs.contains("?untyped email, ?untyped slug"),
        "expected untyped optional template locals in view RBS:\n{view_rbs}"
    );
}

#[test]
fn render_keyword_options_and_template_locals_run_end_to_end_in_emitted_ruby() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\n  create_table \"sites\", force: :cascade do |t|\n    t.string \"slug\", null: false\n  end\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/application_record.rb"),
            b"class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/models/site.rb"),
            b"class Site < ApplicationRecord\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  post "/sql/query", to: "sql#query"
  get "/restricted/:slug", to: "static_sites#show"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/views/static_sites/restricted.html.erb"),
            b"<%# locals: (slug:, meta:) -%>\n<h1><%= slug %></h1><span><%= meta[:role] %></span>\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/sql_controller.rb"),
            br#"class SqlController < ActionController::API
  def query
    if params[:fail] == "1"
      render_measured(json: { error: "invalid_sql" }, status: :unprocessable_entity)
    else
      render_measured(json: { ok: true, rows: [1, 2] })
    end
  end

  private

  def render_measured(**options)
    render(**options)
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/static_sites_controller.rb"),
            br#"class StaticSitesController < ActionController::Base
  def show
    render template: "static_sites/restricted", layout: false, status: :forbidden,
      locals: { slug: params[:slug], meta: { role: "guest" } }
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let src_dir = std::env::temp_dir().join(format!("rh_render_locals_src_{}", std::process::id()));
    let out_dir = std::env::temp_dir().join(format!("rh_render_locals_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    let emitted =
        roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby)
            .expect("target_files");
    roundhouse::project::write_to_dir(&emitted, &out_dir).expect("write_to_dir");

    let script = r##"
require_relative "boot"
require_relative "app/views/static_sites/restricted"
require_relative "app/controllers/sql_controller"
require_relative "app/controllers/static_sites_controller"

sql = SqlController.new
sql.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/sql/query" }, {})
sql.params = {}
sql.process_action(:query)
raise "sql ok status=#{sql.response.status} body=#{sql.response.body.inspect}" unless sql.response.status == 200 && sql.response.body.include?('"ok":true')
raise "sql content_type=#{sql.response.content_type.inspect}" unless sql.response.content_type.to_s.include?("application/json")

sql_err = SqlController.new
sql_err.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "POST", "PATH_INFO" => "/sql/query" }, { "fail" => "1" })
sql_err.params = { "fail" => "1" }
sql_err.process_action(:query)
raise "sql err status=#{sql_err.response.status} body=#{sql_err.response.body.inspect}" unless sql_err.response.status == 422 && sql_err.response.body.include?('"error":"invalid_sql"')

site = StaticSitesController.new
site.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/restricted/secret" }, { "slug" => "secret" })
site.params = { "slug" => "secret" }
site.process_action(:show)
raise "restricted status=#{site.response.status} body=#{site.response.body.inspect}" unless site.response.status == 403 && site.response.body.include?("<h1>secret</h1>") && site.response.body.include?("<span>guest</span>")

puts "RENDER_OPTIONS_AND_TEMPLATE_LOCALS_OK"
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
    assert!(String::from_utf8_lossy(&out.stdout).contains("RENDER_OPTIONS_AND_TEMPLATE_LOCALS_OK"));
}

#[test]
fn non_literal_template_locals_reports_compile_time_diagnostic() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            b"Rails.application.routes.draw { get '/s', to: 'sites#show' }\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/sites/show.html.erb"),
            b"<%# locals: (slug:) -%>\n<h1><%= slug %></h1>\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/sites_controller.rb"),
            br#"class SitesController < ActionController::Base
  def show
    values = { slug: "secret" }
    render :show, locals: values
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let mut app = ingest_app_from_tree(files).expect("ingest");
    let (_, diags) = roundhouse::emit::diagnostics::scope(|| {
        roundhouse::session::analyze_and_lower(&mut app);
        let _ = ruby::emit_spinel(&app);
    });
    assert!(
        diags.iter().any(|d| matches!(
            &d.kind,
            roundhouse::diagnostic::DiagnosticKind::LowerResidue { reason, .. }
                if reason.as_str() == "dynamic_template_locals_not_modelled"
        )),
        "expected dynamic_template_locals_not_modelled diagnostic, got: {diags:?}"
    );
}

#[test]
fn html_escaping_collisions_eval_order_json_erb_and_root_fallback_run_end_to_end() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  get "/xss", to: "edge#xss"
  get "/safe_html", to: "edge#safe_html"
  get "/order", to: "edge#order"
  get "/keywords", to: "edge#keywords"
  get "/ivar_vs_local", to: "edge#ivar_vs_local"
  get "/io_local", to: "edge#io_local"
  get "/root_fallback", to: "edge#root_fallback"
  get "/notice_override", to: "edge#notice_override"
  get "/json_view", to: "edge#json_view"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/order.html.erb"),
            b"<%# locals: (a:, z:) -%>\nz=<%= z %>,a=<%= a %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/keywords.html.erb"),
            b"c1=<%= local_assigns[:class] %>,c2=<%= local_assigns[:class_] %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/ivar_vs_local.html.erb"),
            b"ivar=<%= @title %>,local=<%= local_assigns[:title] %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/io_local.html.erb"),
            b"<%# locals: (io:) -%>\nio=<%= io %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/not_found.html.erb"),
            b"missing=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/notice_override.html.erb"),
            b"<%# locals: (notice:) -%>\nnotice=<%= notice %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/json_view.json.erb"),
            b"<%# locals: (slug:) -%>\n{\"slug\":\"<%= slug %>\"}\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/edge_controller.rb"),
            br#"class EdgeController < ActionController::Base
  def xss
    render_opts(html: "<script>alert(1)</script>")
  end

  def safe_html
    render_opts(html: "<b>ok</b>".html_safe)
  end

  def order
    @seq = 0
    render :order, layout: false, locals: { z: next_val, a: next_val }
  end

  def keywords
    render :keywords, layout: false, locals: { class: "A", class_: "B" }
  end

  def ivar_vs_local
    @title = "instance"
    render :ivar_vs_local, layout: false, locals: { title: "local" }
  end

  def io_local
    render :io_local, layout: false, locals: { io: "secret" }
  end

  def root_fallback
    render "not_found", layout: false, locals: { slug: "secret" }
  end

  def notice_override
    render :notice_override, layout: false, locals: { notice: "local-notice" }
  end

  def json_view
    render :json_view, format: :json, layout: false, locals: { slug: "secret" }
  end

  private

  def render_opts(**options)
    render(**options)
  end

  def next_val
    @seq += 1
  end
end
"#
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let src_dir = std::env::temp_dir().join(format!("rh_render_edge_src_{}", std::process::id()));
    let out_dir = std::env::temp_dir().join(format!("rh_render_edge_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&src_dir);
    let _ = std::fs::remove_dir_all(&out_dir);
    for (rel, bytes) in &files {
        let full = src_dir.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, bytes).unwrap();
    }

    let mut app = ingest_app_from_tree(files).expect("ingest");
    roundhouse::session::analyze_and_lower(&mut app);

    let emitted =
        roundhouse::project::target_files(&app, &src_dir, roundhouse::project::BuildTarget::Ruby)
            .expect("target_files");
    roundhouse::project::write_to_dir(&emitted, &out_dir).expect("write_to_dir");

    let script = r##"
require_relative "boot"
require_relative "app/views/edge/order"
require_relative "app/views/edge/keywords"
require_relative "app/views/edge/ivar_vs_local"
require_relative "app/views/edge/io_local"
require_relative "app/views/not_found"
require_relative "app/views/edge/notice_override"
require_relative "app/views/edge/json_view_json"
require_relative "app/controllers/edge_controller"

def run(action)
  c = EdgeController.new
  c.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/#{action}" }, {})
  c.params = {}
  c.process_action(action)
  c.response.body.to_s.strip
end

xss = run(:xss)
raise "xss not escaped: #{xss.inspect}" unless xss == "&lt;script&gt;alert(1)&lt;/script&gt;"

safe = run(:safe_html)
raise "safe html escaped: #{safe.inspect}" unless safe == "<b>ok</b>"

order = run(:order)
raise "eval order wrong: #{order.inspect}" unless order == "z=1,a=2"

kw = run(:keywords)
raise "keywords wrong: #{kw.inspect}" unless kw == "c1=A,c2=B"

iv = run(:ivar_vs_local)
raise "ivar_vs_local wrong: #{iv.inspect}" unless iv == "ivar=instance,local=local"

io = run(:io_local)
raise "io_local wrong: #{io.inspect}" unless io == "io=secret"

root = run(:root_fallback)
raise "root_fallback wrong: #{root.inspect}" unless root == "missing=secret"

nt = run(:notice_override)
raise "notice_override wrong: #{nt.inspect}" unless nt == "notice=local-notice"

js = run(:json_view)
raise "json_view wrong: #{js.inspect}" unless js == '{"slug":"secret"}'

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
        "ruby script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ALL_EDGE_CASES_OK"));
}
