//! End-to-end tests for:
//! 1. Dynamic `render(**options)` with `json:`, `plain:`, `html:`, and `status:`
//!    forwarded to `ActionController::Base#render`.
//! 2. Non-partial template renders passing `locals: { ... }` (and templates
//!    declaring `<%# locals: (...) %>`).

#[path = "support/prerequisite.rs"]
mod prerequisite;
#[path = "support/scratch.rs"]
mod scratch;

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
        ctrl.contains("_rh_local_0 = @params[\"slug\"]")
            && ctrl.contains(
                "Views::StaticSites.restricted(@flash[:notice], @flash[:alert], \"user@example.com\", _rh_local_0)"
            ),
        "expected computed template local hoisted before view args:\n{ctrl}"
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

    let src_dir = scratch::dir("rh_render_locals_src");
    let out_dir = scratch::dir("rh_render_locals_out");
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

    let Some(out) = prerequisite::output_of(
        std::process::Command::new("ruby")
            .arg("-e")
            .arg(script)
            .current_dir(&out_dir),
    ) else {
        return;
    };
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
  get "/sentinel_json", to: "edge#sentinel_json"
  get "/splat_template", to: "edge#splat_template"
  get "/order", to: "edge#order"
  get "/temp_collision", to: "edge#temp_collision"
  get "/option_order", to: "edge#option_order"
  get "/keywords", to: "edge#keywords"
  get "/hyphen_key", to: "edge#hyphen_key"
  get "/omitted_extra", to: "edge#omitted_extra"
  get "/ivar_vs_local", to: "edge#ivar_vs_local"
  get "/helper_parens", to: "edge#helper_parens"
  get "/io_local", to: "edge#io_local"
  get "/root_fallback", to: "edge#root_fallback"
  get "/format_root", to: "edge#format_root"
  get "/notice_override", to: "edge#notice_override"
  get "/headerless_notice_nil", to: "edge#headerless_notice_nil"
  get "/headerless_notice_omitted", to: "edge#headerless_notice_omitted"
  get "/json_view", to: "edge#json_view"
  get "/inherited_sub", to: "sub#show"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/helpers/application_helper.rb"),
            b"module ApplicationHelper\n  def title\n    \"from-helper\"\n  end\nend\n".to_vec(),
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
            PathBuf::from("app/views/edge/hyphen_key.html.erb"),
            b"dn=<%= local_assigns[\"display-name\"] %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/omitted_extra.html.erb"),
            b"sub=<%= local_assigns[:subtitle] %>,title=<%= title %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/ivar_vs_local.html.erb"),
            b"ivar=<%= @title %>,local=<%= local_assigns[:title] %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/helper_parens.html.erb"),
            b"ivar=<%= @title %>,bare=<%= title %>,call=<%= title() %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/io_local.html.erb"),
            b"<%# locals: (io:) -%>\n<% _io = \"label\" %>io=<%= io %>,_io=<%= _io %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/not_found.html.erb"),
            b"missing=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/format_root.json.erb"),
            b"{\"json\":true}\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/format_root.html.erb"),
            b"root=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/notice_override.html.erb"),
            b"<%# locals: (notice:) -%>\nnotice=<%= notice %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/headerless_notice.html.erb"),
            b"notice=<%= notice.inspect %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/json_view.json.erb"),
            b"<%# locals: (slug:) -%>\n{\"slug\":\"<%= slug %>\"}\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/edge/splat_template.html.erb"),
            b"splat=ok\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/sub/show.html.erb"),
            b"<%# locals: (slug:) -%>\nsub=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/base_controller.rb"),
            br#"class BaseController < ActionController::Base
  def show
    render :show, layout: false, locals: { slug: "from-base" }
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/sub_controller.rb"),
            b"class SubController < BaseController\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/edge_controller.rb"),
            br##"# frozen_string_literal: true
class EdgeController < ActionController::Base
  def xss
    render_opts(html: "<script>alert(1)</script>")
  end

  def safe_html
    render_opts(html: "<b>ok</b>".html_safe)
  end

  def sentinel_json
    render_opts(json: "__roundhouse_render_unset__")
  end

  def splat_template
    opts = { status: :created }
    render :splat_template, layout: false, **opts
  end

  def order
    @seq = 0
    render :order, layout: false, locals: { z: next_val, a: next_val }
  end

  def temp_collision
    @seq = 0
    _rh_local_0 = "original"
    body = render_to_string :order, locals: { z: next_val, a: _rh_local_0 }
    render plain: "#{body.strip}|after=#{_rh_local_0}"
  end

  def option_order
    @flag = false
    render :order, layout: false, status: status_for_flag, locals: { z: set_flag, a: "ok" }
  end

  def keywords
    render :keywords, layout: false, locals: { class: "A", class_: "B" }
  end

  def hyphen_key
    render :hyphen_key, layout: false, locals: { "display-name" => "ok" }
  end

  def omitted_extra
    render :omitted_extra, layout: false, locals: { title: "new" }
  end

  def ivar_vs_local
    @title = "instance"
    render :ivar_vs_local, layout: false, locals: { title: "local" }
  end

  def helper_parens
    @title = "instance"
    render :helper_parens, layout: false, locals: { title: "local" }
  end

  def io_local
    render :io_local, layout: false, locals: { io: "secret" }
  end

  def root_fallback
    render "not_found", layout: false, locals: { slug: "secret" }
  end

  def format_root
    render "format_root", layout: false, locals: { slug: "hit-root" }
  end

  def notice_override
    render :notice_override, layout: false, locals: { notice: "local-notice" }
  end

  def headerless_notice_nil
    flash[:notice] = "saved"
    render :headerless_notice, layout: false, locals: { notice: nil }
  end

  def headerless_notice_omitted
    flash[:notice] = "saved"
    render :headerless_notice, layout: false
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

  def status_for_flag
    @flag ? :unprocessable_entity : :ok
  end

  def set_flag
    @flag = true
    "flagged"
  end
end
"##
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let src_dir = scratch::dir("rh_render_edge_src");
    let out_dir = scratch::dir("rh_render_edge_out");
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
require_relative "app/views/edge/hyphen_key"
require_relative "app/views/edge/omitted_extra"
require_relative "app/views/edge/ivar_vs_local"
require_relative "app/views/edge/helper_parens"
require_relative "app/views/edge/io_local"
require_relative "app/views/not_found"
require_relative "app/views/format_root"
require_relative "app/views/edge/notice_override"
require_relative "app/views/edge/headerless_notice"
require_relative "app/views/edge/json_view_json"
require_relative "app/views/edge/splat_template"
require_relative "app/views/sub/show"
require_relative "app/controllers/base_controller"
require_relative "app/controllers/sub_controller"
require_relative "app/controllers/edge_controller"

def run_resp(action)
  c = EdgeController.new
  c.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/#{action}" }, {})
  c.params = {}
  c.process_action(action)
  c.response
end

def run(action)
  run_resp(action).body.to_s.strip
end

xss = run(:xss)
raise "xss not escaped: #{xss.inspect}" unless xss == "&lt;script&gt;alert(1)&lt;/script&gt;"

safe = run(:safe_html)
raise "safe html escaped: #{safe.inspect}" unless safe == "<b>ok</b>"

sj = run_resp(:sentinel_json)
raise "sentinel_json wrong: status=#{sj.status} ct=#{sj.content_type.inspect} body=#{sj.body.inspect}" unless sj.status == 200 && sj.content_type.to_s.include?("application/json") && sj.body == "__roundhouse_render_unset__"

sp = run_resp(:splat_template)
raise "splat_template wrong: status=#{sp.status} body=#{sp.body.inspect}" unless sp.status == 201 && sp.body.to_s.strip == "splat=ok"

order = run(:order)
raise "eval order wrong: #{order.inspect}" unless order == "z=1,a=2"

tc = run(:temp_collision)
raise "temp_collision wrong: #{tc.inspect}" unless tc == "z=1,a=original|after=original"

oo = run_resp(:option_order)
raise "option_order wrong: status=#{oo.status} body=#{oo.body.inspect}" unless oo.status == 200 && oo.body.to_s.strip == "z=flagged,a=ok"

kw = run(:keywords)
raise "keywords wrong: #{kw.inspect}" unless kw == "c1=A,c2=B"

hk = run(:hyphen_key)
raise "hyphen_key wrong: #{hk.inspect}" unless hk == "dn=ok"

oe = run(:omitted_extra)
raise "omitted_extra wrong: #{oe.inspect}" unless oe == "sub=,title=new"

iv = run(:ivar_vs_local)
raise "ivar_vs_local wrong: #{iv.inspect}" unless iv == "ivar=instance,local=local"

hp = run(:helper_parens)
raise "helper_parens wrong: #{hp.inspect}" unless hp == "ivar=instance,bare=local,call=from-helper"

io = run(:io_local)
raise "io_local wrong: #{io.inspect}" unless io == "io=secret,_io=label"

root = run(:root_fallback)
raise "root_fallback wrong: #{root.inspect}" unless root == "missing=secret"

fr = run(:format_root)
raise "format_root wrong: #{fr.inspect}" unless fr == "root=hit-root"

nt = run(:notice_override)
raise "notice_override wrong: #{nt.inspect}" unless nt == "notice=local-notice"

hn_nil = run(:headerless_notice_nil)
raise "headerless_notice_nil wrong: #{hn_nil.inspect}" unless hn_nil == "notice=nil"

hn_omitted = run(:headerless_notice_omitted)
raise "headerless_notice_omitted wrong: #{hn_omitted.inspect}" unless hn_omitted == 'notice=&quot;saved&quot;'

js = run(:json_view)
raise "json_view wrong: #{js.inspect}" unless js == '{"slug":"secret"}'

sub = SubController.new
sub.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/inherited_sub" }, {})
sub.params = {}
sub.process_action(:show)
raise "inherited_sub wrong: #{sub.response.body.inspect}" unless sub.response.body.to_s.strip == "sub=from-base"

puts "ALL_EDGE_CASES_OK"
"##;

    let Some(out) = prerequisite::output_of(
        std::process::Command::new("ruby")
            .arg("-e")
            .arg(script)
            .current_dir(&out_dir),
    ) else {
        return;
    };
    assert!(
        out.status.success(),
        "ruby script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("ALL_EDGE_CASES_OK"));
}

#[test]
fn pass2_forwarded_options_splat_locals_inheritance_and_json_targets_run_end_to_end() {
    let files: HashMap<PathBuf, Vec<u8>> = [
        (
            PathBuf::from("db/schema.rb"),
            b"ActiveRecord::Schema.define do\nend\n".to_vec(),
        ),
        (
            PathBuf::from("config/routes.rb"),
            br#"Rails.application.routes.draw do
  get "/layout_false_plain", to: "pass2#layout_false_plain"
  get "/layout_named_plain", to: "pass2#layout_named_plain"
  get "/jsonp_default", to: "pass2#jsonp_default"
  get "/jsonp_charset", to: "pass2#jsonp_charset"
  get "/jsonp_blank", to: "pass2#jsonp_blank"
  get "/callback_without_json", to: "pass2#callback_without_json"
  get "/plain_nil", to: "pass2#plain_nil"
  get "/html_nil", to: "pass2#html_nil"
  get "/opts_layout_override", to: "pass2#opts_layout_override"
  get "/anon_fwd_layout", to: "pass2#anon_fwd_layout"
  get "/splat_with_locals", to: "pass2#splat_with_locals"
  get "/template_splat_with_locals", to: "pass2#template_splat_with_locals"
  get "/anon_fwd_with_locals", to: "pass2#anon_fwd_with_locals"
  get "/computed_local_mutates_ivar", to: "pass2#computed_local_mutates_ivar"
  get "/binding_collision", to: "pass2#binding_collision"
  get "/presence_binding_collision", to: "pass2#presence_binding_collision"
  get "/json_only_locals", to: "pass2#json_only_locals"
  get "/dual_fmt", to: "pass2#dual_fmt"
  get "/chain_leaf_base", to: "chain_leaf#from_base"
  get "/chain_leaf_middle", to: "chain_leaf#from_middle"
  get "/chain_middle_base", to: "chain_middle#from_base"
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/views/layouts/application.html.erb"),
            b"LAYOUT[<%= yield %>]\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/plain_tpl.html.erb"),
            b"plain-tpl\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/splat_locals.html.erb"),
            b"slug=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/computed_state.html.erb"),
            b"title=<%= @title %>,slug=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/binding_collision.html.erb"),
            b"<% title_ = \"scratch\" %>ivar=<%= @title %>,local=<%= local_assigns[:title] %>,scratch=<%= title_ %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/presence_collision.html.erb"),
            b"<% __rh_has_notice_ = \"flag\" %>n=<%= notice.inspect %>,f=<%= __rh_has_notice_ %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/json_only.json.erb"),
            b"{\"slug\":\"<%= slug %>\"}\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/dual_fmt.html.erb"),
            b"html=<%= slug %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/pass2/dual_fmt.json.erb"),
            b"{\"slug\":\"<%= slug %>\"}\n".to_vec(),
        ),
        (
            PathBuf::from("app/views/chain_leaf/show.html.erb"),
            b"<%# locals: (slug: nil) -%>\nleaf=<%= slug.inspect %>\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_base_controller.rb"),
            br#"class ChainBaseController < ActionController::Base
  def from_base
    render :show, layout: false, locals: { slug: "base" }
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_middle_controller.rb"),
            br#"class ChainMiddleController < ChainBaseController
  def from_middle
    render :show, layout: false
  end
end
"#
            .to_vec(),
        ),
        (
            PathBuf::from("app/controllers/chain_leaf_controller.rb"),
            b"class ChainLeafController < ChainMiddleController\nend\n".to_vec(),
        ),
        (
            PathBuf::from("app/controllers/pass2_controller.rb"),
            br##"# frozen_string_literal: true
class Pass2Controller < ActionController::Base
  def layout_false_plain
    render_opts(plain: "ok", layout: false)
  end

  def layout_named_plain
    render_opts(plain: "ok", layout: "application")
  end

  def jsonp_default
    render_opts(json: { ok: true, tag: "<a>" }, callback: "cb")
  end

  def jsonp_charset
    render_opts(json: { ok: true }, callback: "cb", content_type: "application/json; charset=iso-8859-1")
  end

  def jsonp_blank
    render_opts(json: { ok: true }, callback: "   ")
  end

  def callback_without_json
    render_opts(plain: "ok", callback: "cb")
  end

  def plain_nil
    render_opts(plain: nil)
  end

  def html_nil
    render_opts(html: nil)
  end

  def opts_layout_override
    opts = { status: :created, layout: "other" }
    render :plain_tpl, **opts, layout: false
  end

  def anon_fwd_layout
    display_plain(status: :created)
  end

  def splat_with_locals
    opts = { status: :created }
    render :splat_locals, layout: false, locals: { slug: "from-splat" }, **opts
  end

  def template_splat_with_locals
    opts = { status: :accepted }
    render template: "pass2/splat_locals", layout: false, locals: { slug: "from-tpl-splat" }, **opts
  end

  def anon_fwd_with_locals
    display_locals(status: :created)
  end

  def computed_local_mutates_ivar
    @title = "old"
    render :computed_state, layout: false, locals: { slug: update_title }
  end

  def binding_collision
    @title = "instance"
    render :binding_collision, layout: false, locals: { title: "local" }
  end

  def presence_binding_collision
    flash[:notice] = "saved"
    render :presence_collision, layout: false, locals: { notice: nil }
  end

  def json_only_locals
    render :json_only, layout: false, locals: { slug: "solo-json" }
  end

  def dual_fmt
    respond_to do |format|
      format.html { render :dual_fmt, layout: false, locals: { slug: "html-val" } }
      format.json { render :dual_fmt, layout: false, locals: { slug: "json-val" } }
    end
  end

  private

  def render_opts(**options)
    render(**options)
  end

  def display_plain(**)
    render :plain_tpl, layout: false, **
  end

  def display_locals(**)
    render :splat_locals, layout: false, locals: { slug: "from-anon-fwd" }, **
  end

  def update_title
    @title = "new"
    "slug-ok"
  end
end
"##
            .to_vec(),
        ),
    ]
    .into_iter()
    .collect();

    let src_dir = scratch::dir("rh_render_pass2_src");
    let out_dir = scratch::dir("rh_render_pass2_out");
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
require_relative "app/views/layouts/application"
require_relative "app/views/pass2/plain_tpl"
require_relative "app/views/pass2/splat_locals"
require_relative "app/views/pass2/computed_state"
require_relative "app/views/pass2/binding_collision"
require_relative "app/views/pass2/presence_collision"
require_relative "app/views/pass2/json_only_json"
require_relative "app/views/pass2/dual_fmt"
require_relative "app/views/pass2/dual_fmt_json"
require_relative "app/views/chain_leaf/show"
require_relative "app/controllers/chain_base_controller"
require_relative "app/controllers/chain_middle_controller"
require_relative "app/controllers/chain_leaf_controller"
require_relative "app/controllers/pass2_controller"

def run_resp(action, path = "/#{action}", fmt = nil)
  c = Pass2Controller.new
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => path }
  env["HTTP_ACCEPT"] = "application/json" if fmt == :json
  c.request = ActionDispatch::Request.new(env, {})
  c.request_format = fmt unless fmt.nil?
  c.params = {}
  c.process_action(action)
  c.response
end

r = run_resp(:layout_false_plain)
raise "layout_false_plain: #{r.status} #{r.content_type.inspect} #{r.body.inspect}" unless r.status == 200 && r.content_type.to_s.start_with?("text/plain") && r.body == "ok"

raised = false
begin
  run_resp(:layout_named_plain)
rescue ArgumentError
  raised = true
end
raise "layout_named_plain should raise ArgumentError" unless raised

r = run_resp(:jsonp_default)
raise "jsonp_default: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type.to_s.start_with?("text/javascript") && r.body == '/**/cb({"ok":true,"tag":"\u003ca\u003e"})'

r = run_resp(:jsonp_charset)
raise "jsonp_charset: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type == "text/javascript; charset=iso-8859-1" && r.body == '/**/cb({"ok":true})'

r = run_resp(:jsonp_blank)
raise "jsonp_blank: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type.to_s.start_with?("application/json") && r.body == '{"ok":true}'

raised_cb = false
begin
  run_resp(:callback_without_json)
rescue ArgumentError
  raised_cb = true
end
raise "callback_without_json should raise ArgumentError" unless raised_cb

r = run_resp(:plain_nil)
raise "plain_nil: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type.to_s.start_with?("text/plain") && r.body == ""

r = run_resp(:html_nil)
raise "html_nil: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type.to_s.start_with?("text/html") && r.body == ""

r = run_resp(:opts_layout_override)
raise "opts_layout_override: status=#{r.status} body=#{r.body.inspect}" unless r.status == 201 && r.body.to_s.strip == "plain-tpl"

r = run_resp(:anon_fwd_layout)
raise "anon_fwd_layout: status=#{r.status} body=#{r.body.inspect}" unless r.status == 201 && r.body.to_s.strip == "plain-tpl"

r = run_resp(:splat_with_locals)
raise "splat_with_locals: status=#{r.status} body=#{r.body.inspect}" unless r.status == 201 && r.body.to_s.strip == "slug=from-splat"

r = run_resp(:template_splat_with_locals)
raise "template_splat_with_locals: status=#{r.status} body=#{r.body.inspect}" unless r.status == 202 && r.body.to_s.strip == "slug=from-tpl-splat"

r = run_resp(:anon_fwd_with_locals)
raise "anon_fwd_with_locals: status=#{r.status} body=#{r.body.inspect}" unless r.status == 201 && r.body.to_s.strip == "slug=from-anon-fwd"

r = run_resp(:computed_local_mutates_ivar)
raise "computed_local_mutates_ivar: body=#{r.body.inspect}" unless r.body.to_s.strip == "title=new,slug=slug-ok"

r = run_resp(:binding_collision)
raise "binding_collision: body=#{r.body.inspect}" unless r.body.to_s.strip == "ivar=instance,local=local,scratch=scratch"

r = run_resp(:presence_binding_collision)
raise "presence_binding_collision: body=#{r.body.inspect}" unless r.body.to_s.strip == "n=nil,f=flag"

r = run_resp(:json_only_locals)
raise "json_only_locals: ct=#{r.content_type.inspect} body=#{r.body.inspect}" unless r.content_type.to_s.start_with?("application/json") && r.body.to_s.strip == '{"slug":"solo-json"}'

r_html = run_resp(:dual_fmt, "/dual_fmt")
raise "dual_fmt html: body=#{r_html.body.inspect}" unless r_html.body.to_s.strip == "html=html-val"

r_json = run_resp(:dual_fmt, "/dual_fmt.json", :json)
raise "dual_fmt json: ct=#{r_json.content_type.inspect} body=#{r_json.body.inspect}" unless r_json.content_type.to_s.start_with?("application/json") && r_json.body.to_s.strip == '{"slug":"json-val"}'

leaf_a = ChainLeafController.new
leaf_a.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/chain_leaf_base" }, {})
leaf_a.params = {}
leaf_a.process_action(:from_base)
raise "chain_leaf from_base: #{leaf_a.response.body.inspect}" unless leaf_a.response.body.to_s.strip == 'leaf=&quot;base&quot;'

leaf_b = ChainLeafController.new
leaf_b.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/chain_leaf_middle" }, {})
leaf_b.params = {}
leaf_b.process_action(:from_middle)
raise "chain_leaf from_middle: #{leaf_b.response.body.inspect}" unless leaf_b.response.body.to_s.strip == "leaf=nil"

mid_missing = false
begin
  mid = ChainMiddleController.new
  mid.request = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/chain_middle_base" }, {})
  mid.params = {}
  mid.process_action(:from_base)
rescue ActionView::MissingTemplate
  mid_missing = true
end
raise "chain_middle from_base should raise MissingTemplate" unless mid_missing

puts "PASS2_EDGE_CASES_OK"
"##;

    let Some(out) = prerequisite::output_of(
        std::process::Command::new("ruby")
            .arg("-e")
            .arg(script)
            .current_dir(&out_dir),
    ) else {
        return;
    };
    assert!(
        out.status.success(),
        "ruby script failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("PASS2_EDGE_CASES_OK"));
}
