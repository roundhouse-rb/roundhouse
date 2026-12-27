//! `button_to ..., params:` emits hidden inputs (not a `params="..."` button
//! attribute), `form_with ..., multipart: true` emits
//! `enctype="multipart/form-data"`, `f.file_field :files, multiple: true`
//! emits `name="files[]"`, and `IO.copy_stream(uploaded_file, out)` works
//! with `ActionDispatch::Http::UploadedFile`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn button_to_params_form_multipart_file_multiple_and_copy_stream() {
    let routes = r#"
Rails.application.routes.draw do
  post   "sites",       to: "sites#create",  as: :sites
  post   "sites/files", to: "sites#upload",  as: :site_files
  delete "sites/files", to: "sites#destroy"
  get    "sites/edit",  to: "sites#edit",    as: :site_edit
end
"#;
    let controller = r#"
class SitesController < ApplicationController
  def edit
    @editor = params[:editor] == "1"
    @token = "tok_secret"
    @entries = ["index.html", "docs/guide.html"]
    @allow_many = @editor
  end

  def create
    head :ok
  end

  def upload
    head :ok
  end

  def destroy
    head :ok
  end
end
"#;
    let view = r#"
<% @entries.each do |entry| %>
  <%= button_to "remover", site_files_path, method: :delete, class: "danger",
        params: @editor ? { path: entry } : { path: entry, token: @token } %>
<% end %>
<%= button_to "nested", site_files_path, params: { a: { b: "1" }, tags: ["x", "y"], empty: nil } %>
<% queue = ["first_id", "second_label"] %>
<%= button_to site_files_path, params: { id: queue.shift } do %><%= queue.shift %><% end %>
<%= form_with url: site_files_path, multipart: true do |f| %>
  <input type="file" name="raw_files[]" multiple required>
  <%= f.text_field :dir %>
  <%= f.submit "Enviar" %>
<% end %>
<%= form_with url: sites_path do |f| %>
  <%= f.file_field :files, multiple: true, include_hidden: false %>
  <%= f.file_field :extras, multiple: true, include_hidden: true %>
  <%= f.file_field :dyn_files, multiple: @allow_many, include_hidden: true %>
  <% dyn_names = ["picked[]", "unused[]"] %>
  <%= f.file_field :named, name: dyn_names.shift, multiple: true, include_hidden: true %>
  <%= f.submit "Publicar" %>
<% end %>
"#;
    let copier = r#"
class FileCopier
  def self.copy_to_file(io, dst_path)
    io.rewind if io.respond_to?(:rewind)
    File.open(dst_path, "wb") { |out| IO.copy_stream(io, out) }
  end

  def self.copy_with_splat(src, dst_and_len)
    IO.copy_stream(src, *dst_and_len)
  end
end
"#;
    let helper = r#"
module SitesHelper
  def dynamic_button(url, opts)
    button_to(url, **opts) { "Go" }
  end

  def ordered_helper_button(url, queue)
    button_to(url, params: { id: queue.shift }) { queue.shift }
  end
end
"#;
    let run = emit_and_run::empty_app()
        .write("config/routes.rb", routes)
        .write("app/controllers/sites_controller.rb", controller)
        .write("app/helpers/sites_helper.rb", helper)
        .write("app/views/sites/edit.html.erb", view)
        .write("app/models/file_copier.rb", copier)
        .run_ruby(
            r#"
require "tmpdir"

html_editor = Views::Sites.edit(true, true, ["index.html"], "tok_secret")
raise "must not emit params attr on button: #{html_editor}" if html_editor.include?("params=")
raise "missing path hidden input: #{html_editor}" unless html_editor.include?('<input type="hidden" name="path" value="index.html" />')
raise "unexpected token input for editor: #{html_editor}" if html_editor.include?('name="token"')

html_token = Views::Sites.edit(false, false, ["docs/guide.html"], "tok_secret")
raise "missing path input: #{html_token}" unless html_token.include?('<input type="hidden" name="path" value="docs/guide.html" />')
raise "missing token input: #{html_token}" unless html_token.include?('<input type="hidden" name="token" value="tok_secret" />')

# Nested hash, array, and nil params.
raise "missing nested a[b]: #{html_editor}" unless html_editor.include?('<input type="hidden" name="a[b]" value="1" />')
raise "missing tags[] x: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="x" />')
raise "missing tags[] y: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="y" />')
raise "missing nil empty: #{html_editor}" unless html_editor.include?('<input type="hidden" name="empty" />')

# Block button_to evaluates params: before the block body (queue.shift -> id="first_id", label="second_label").
raise "block button_to eval order wrong: #{html_editor}" unless html_editor.include?('>second_label</button>') && html_editor.include?('<input type="hidden" name="id" value="first_id" />')

# SafeString attribute-quote escaping and to_param conversion in button_to_params, button_to, and button_to_html.
safe_breakout = ActionView::ViewHelpers.raw('" data-extra="x')
escaped_params = ActionView::ViewHelpers.button_to_params({ safe_breakout => safe_breakout })
raise "SafeString quote breakout in params: #{escaped_params}" if escaped_params.include?('data-extra="x"')
raise "missing &quot; escape: #{escaped_params}" unless escaped_params.include?('name="&quot; data-extra=&quot;x" value="&quot; data-extra=&quot;x"')

slug_obj = Struct.new(:slug) do
  def to_param; slug; end
  def to_s; "Display name"; end
end.new("user-slug")
slug_params = ActionView::ViewHelpers.button_to_params({ user: slug_obj })
raise "expected to_param value user-slug, got: #{slug_params}" unless slug_params.include?('value="user-slug"')

rt_btn = ActionView::ViewHelpers.button_to("Go", "/go", { params: { k: "v" } })
raise "runtime button_to leaked params attr: #{rt_btn}" if rt_btn.include?("params=")
raise "runtime button_to missing hidden input: #{rt_btn}" unless rt_btn.include?('<input type="hidden" name="k" value="v" />')

rt_btn_html = SitesHelper.dynamic_button("/go", { params: { k: "v" } })
raise "runtime button_to_html leaked params attr: #{rt_btn_html}" if rt_btn_html.include?("params=")
raise "runtime button_to_html missing hidden input: #{rt_btn_html}" unless rt_btn_html.include?('<input type="hidden" name="k" value="v" />')

helper_queue = ["h_id", "h_label"]
helper_btn = SitesHelper.ordered_helper_button("/go", helper_queue)
raise "helper block button_to eval order wrong: #{helper_btn}" unless helper_btn.include?('>h_label</button>') && helper_btn.include?('<input type="hidden" name="id" value="h_id" />')

# form_with multipart: true emits enctype="multipart/form-data" even with raw <input type="file">.
multipart_count = html_editor.scan('enctype="multipart/form-data"').size
raise "expected 2 multipart forms (explicit + file_field), got #{multipart_count}: #{html_editor}" unless multipart_count == 2

# file_field :files, multiple: true, include_hidden: false emits exact generated input with name="files[]" and id="files".
raise "missing generated files[] input: #{html_editor}" unless html_editor.include?('<input multiple="multiple" type="file" name="files[]" id="files" />')
raise "must not emit include_hidden attr: #{html_editor}" if html_editor.include?('include_hidden=')
raise "must not emit hidden input for files[]: #{html_editor}" if html_editor.include?('name="files[]" type="hidden"')

# file_field :extras, multiple: true, include_hidden: true prepends the hidden input and drops include_hidden attr.
raise "missing hidden input for extras[]: #{html_editor}" unless html_editor.include?('<input name="extras[]" type="hidden" value="" />')
raise "missing file input for extras[]: #{html_editor}" unless html_editor.include?('<input multiple="multiple" type="file" name="extras[]" id="extras" />')

# Dynamic multiple: @allow_many updates name suffix, multiple attr, and companion hidden input together.
raise "missing dyn_files[] hidden when true: #{html_editor}" unless html_editor.include?('<input name="dyn_files[]" type="hidden" value="" />')
raise "missing dyn_files[] input when true: #{html_editor}" unless html_editor.include?('<input multiple="multiple" type="file" name="dyn_files[]" id="dyn_files" />')
raise "unexpected dyn_files[] hidden when false: #{html_token}" if html_token.include?('name="dyn_files[]" type="hidden"')
raise "expected singular dyn_files when false: #{html_token}" unless html_token.include?('<input type="file" name="dyn_files" id="dyn_files" />')

# Explicit dynamic name: dyn_names.shift is evaluated once and shared by both hidden and file inputs.
raise "missing picked[] hidden input: #{html_editor}" unless html_editor.include?('<input name="picked[]" type="hidden" value="" />')
raise "missing picked[] file input: #{html_editor}" unless html_editor.include?('<input name="picked[]" multiple="multiple" type="file" id="named" />')
raise "name: expression evaluated twice (saw unused[]): #{html_editor}" if html_editor.include?('unused[]')

# IO.copy_stream works with ActionDispatch::Http::UploadedFile (including binary NUL bytes), StringIO, and positional splats.
Dir.mktmpdir do |dir|
  dst = File.join(dir, "out.bin")
  payload = "PNG\x00\x01\xffhello".b
  upload = ActionDispatch::Http::UploadedFile.new(payload, "img.png", "image/png")
  n = FileCopier.copy_to_file(upload, dst)
  raise "wrong byte count: #{n}" unless n == payload.bytesize
  got = File.binread(dst)
  raise "binary mismatch: #{got.bytes.inspect} vs #{payload.bytes.inspect}" unless got.bytes == payload.bytes

  dst2 = File.join(dir, "sio.txt")
  n2 = FileCopier.copy_to_file(StringIO.new("plain-text"), dst2)
  raise "StringIO copy failed: #{n2}" unless n2 == 10 && File.read(dst2) == "plain-text"

  dst3 = File.join(dir, "splat.txt")
  n3 = FileCopier.copy_with_splat(StringIO.new("abcdef"), [dst3, 4])
  raise "splat copy_stream failed: #{n3} #{File.read(dst3).inspect}" unless n3 == 4 && File.read(dst3) == "abcd"
end

puts "OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn io_copy_stream_expression_round_trip_keeps_io_receiver() {
    let parsed = ruby_prism::parse(b"IO.copy_stream(a, b)");
    let stmt = parsed
        .node()
        .as_program_node()
        .unwrap()
        .statements()
        .body()
        .iter()
        .next()
        .unwrap();
    let expr = roundhouse::ingest::ingest_expr(&stmt, "probe.rb").expect("ingest");
    let emitted = roundhouse::emit::ruby::emit_expr(&expr);
    assert_eq!(
        emitted, "IO.copy_stream(a, b)",
        "emit_expr must keep IO.copy_stream untouched for round-trip IR stability"
    );
}

#[test]
fn coderabbit_button_to_form_multipart_and_copy_stream_edge_cases() {
    let app = emit_and_run::empty_app()
        .write("db/schema.rb", "ActiveRecord::Schema[8.0].define(version: 1) do\nend\n")
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  get \"/edges\", to: \"edges#show\"\nend\n",
        )
        .write(
            "app/models/spy_builder.rb",
            r#"class SpyBuilder < ActionView::Helpers::FormBuilder
  def spy_tag
    "spy:#{@options[:multipart]}"
  end
end
"#,
        )
        .write(
            "app/models/shadowed_copier.rb",
            r#"class ShadowedCopier
  module ActionDispatch
  end

  def self.copy(src, dst)
    IO.copy_stream(src, dst)
  end
end
"#,
        )
        .write(
            "app/helpers/edges_helper.rb",
            r#"module EdgesHelper
  def ordered_helper_opts(queue)
    button_to("/x", params: { id: queue.shift }, title: queue.shift) { "Go" }
  end
end
"#,
        )
        .write(
            "app/controllers/edges_controller.rb",
            r#"class EdgesController < ApplicationController
  def show
    @bt_queue = ["id", "title"]
    @ih_queue = ["consumed_ih", "remaining_ih"]
    @dm_queue = [true, false]
    @dis_queue = [false, true]
    @mp_flags = [true, false]
    @enc_static = ["text/plain", "next_static"]
    @enc_dyn = ["text/plain", "next_dyn"]
    @token = "present"
  end
end
"#,
        )
        .write(
            "app/views/edges/show.html.erb",
            r#"<%= button_to("/x", params: { id: @bt_queue.shift }, title: @bt_queue.shift) do %>Go<% end %>
<%= form_with url: "/ff" do |f| %>
  <%= f.file_field :ih_only, multiple: false, include_hidden: @ih_queue.shift %>
  <%= f.file_field :dm_order, disabled: @dm_queue.shift, multiple: @dm_queue.shift %>
  <%= f.file_field :dis_once, multiple: true, include_hidden: true, disabled: @dis_queue.shift %>
<% end %>
<span id="ih-left"><%= @ih_queue.first %></span>
<span id="dis-left"><%= @dis_queue.first %></span>
<%= form_with url: "/cb", builder: SpyBuilder, multipart: @mp_flags.shift do |f| %>
  <%= f.spy_tag %>
<% end %>
<span id="mp-left"><%= @mp_flags.first %></span>
<%= form_with url: "/pred", multipart: @token.present? do |f| %>
  <%= f.text_field :note %>
<% end %>
<%= form_with url: "/dup", html: { multipart: false, multipart: true } do |f| %>
  <%= f.text_field :note %>
<% end %>
<%= form_with url: "/enc-static", multipart: true, html: { enctype: @enc_static.shift } do |f| %>
  <%= f.text_field :note %>
<% end %>
<span id="enc-static-left"><%= @enc_static.first %></span>
<%= form_with url: "/enc-dyn", multipart: @token.present?, html: { enctype: @enc_dyn.shift } do |f| %>
  <%= f.text_field :note %>
<% end %>
<span id="enc-dyn-left"><%= @enc_dyn.first %></span>
"#,
        );

    let run = app.run_ruby(
        r#"
require "tmpdir"

html = Views::Edges.show(
  ["id", "title"],
  [false, true],
  [true, false],
  ["text/plain", "next_dyn"],
  ["text/plain", "next_static"],
  ["consumed_ih", "remaining_ih"],
  [true, false],
  "present"
)

# #2: template + helper block button_to evaluate params: before title:
raise "template button_to order wrong: #{html}" unless html.include?('title="title"') && html.include?('<input type="hidden" name="id" value="id" />')
hq = ["id", "title"]
hbtn = EdgesHelper.ordered_helper_opts(hq)
raise "helper button_to order wrong: #{hbtn}" unless hbtn.include?('title="title"') && hbtn.include?('<input type="hidden" name="id" value="id" />')

# #4: include_hidden evaluated even when multiple: false
raise "include_hidden not evaluated: #{html}" unless html.include?('<span id="ih-left">remaining_ih</span>')
raise "include_hidden leaked attr: #{html}" if html.include?('include_hidden=')

# #5: disabled: queue.shift, multiple: queue.shift with [true, false] -> disabled, singular
raise "dm_order wrong: #{html}" unless html.include?('<input disabled="disabled" type="file" name="dm_order" id="dm_order" />')

# #6: disabled: evaluated once for both hidden and file inputs (queue [false, true] -> enabled, true left)
raise "dis_once evaluated twice: #{html}" unless html.include?('<span id="dis-left">true</span>')
raise "dis_once should not disable hidden: #{html}" unless html.include?('<input name="dis_once[]" type="hidden" value="" />')
raise "dis_once should not disable file: #{html}" unless html.include?('<input multiple="multiple" type="file" name="dis_once[]" id="dis_once" />')

# #7: dynamic multipart: evaluated once and shared with custom builder
raise "cb form missing multipart: #{html}" unless html.include?('enctype="multipart/form-data" action="/cb"')
raise "cb builder saw wrong multipart: #{html}" unless html.include?('spy:true')
raise "cb evaluated multipart twice: #{html}" unless html.include?('<span id="mp-left">false</span>')

# #8 & #10: dynamic predicate multipart and duplicate html: { multipart: false, multipart: true }
raise "pred form missing multipart: #{html}" unless html.include?('enctype="multipart/form-data" action="/pred"')
raise "dup form missing multipart: #{html}" unless html.include?('enctype="multipart/form-data" action="/dup"')

# #11: supplied enctype evaluated once in both static and dynamic multipart branches without duplicate enctype attr
raise "static enctype side effect lost: #{html}" unless html.include?('<span id="enc-static-left">next_static</span>')
raise "dyn enctype side effect lost: #{html}" unless html.include?('<span id="enc-dyn-left">next_dyn</span>')
raise "static enctype duplicated: #{html}" if html.include?('text/plain')

# #1, #3, #9: path-like to_path destination, shadowed ActionDispatch constant, and UTF-16LE byte preservation
Dir.mktmpdir do |dir|
  upload = ActionDispatch::Http::UploadedFile.new("ABC".b, "a.bin", "application/octet-stream")

  path_like = Rails::AppPath.new(File.join(dir, "via_app_path.bin"))
  n1 = ShadowedCopier.copy(upload, path_like)
  raise "path-like copy count wrong: #{n1}" unless n1 == 3
  raise "path-like bytes wrong" unless File.binread(path_like.to_path).bytes == [65, 66, 67]

  upload.rewind
  enc_path = File.join(dir, "enc.bin")
  n2 = File.open(enc_path, "wb:UTF-16LE") { |f| ShadowedCopier.copy(upload, f) }
  raise "encoded IO copy count wrong: #{n2}" unless n2 == 3
  raise "encoded IO transcoded bytes: #{File.binread(enc_path).bytes.inspect}" unless File.binread(enc_path).bytes == [65, 66, 67]
end

puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
    let view_src = std::fs::read_to_string(run.emitted.join("app/views/edges/show.rb"))
        .expect("emitted edges view file");
    assert!(
        !view_src.replace("ActiveSupport.present?(", "").contains(".present?"),
        "dynamic multipart predicate must rewrite .present? for Spinel:\n{view_src}"
    );
}

#[test]
fn button_to_class_and_local_capture_file_field_string_keys_form_order_and_ts_params() {
    let app = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/pass2_controller.rb",
            "class Pass2Controller < ApplicationController\n  def show\n    @dyn_id = 99\n    @ff_choices = [true]\n    @id_vals = [\"first_id\", \"second_enc\"]\n    @mp_flags = [true, false]\n  end\nend\n",
        )
        .write(
            "app/views/pass2/show.html.erb",
            r#"<% title = "old" %>
<%= button_to "/mut", title: title, params: { id: (title = "new") } do %>Go<% end %>
<% payload = { id: 1 } %>
<%= button_to "/pay", params: payload do %><% payload = { id: 2 } %>Go<% end %>
<%= button_to "/cls", class: ["btn", "primary"], params: { id: @dyn_id } do %>Go<% end %>
<%= form_with url: "/ff" do |f| %>
  <%= f.file_field :files, { "name" => "uploads[]", "multiple" => true, "disabled" => true, include_hidden: true } %>
  <%= f.file_field :pics, class: ["upload", "compact"], multiple: @ff_choices.shift %>
<% end %>
<%= form_with url: "/mp-order", multipart: @mp_flags.shift, html: { enctype: @mp_flags.shift } do |f| %>
  <%= f.text_field :note %>
<% end %>
<%= form_with url: "/id-order", multipart: true, html: { id: @id_vals.shift, enctype: @id_vals.shift } do |f| %>
  <%= f.text_field :note %>
<% end %>
"#,
        );

    let run = app.run_ruby(
        r#"
html = Views::Pass2.show(99, [true], ["first_id", "second_enc"], [true, false])

# Local read `title` captured before later `params:` reassigns it:
raise "title capture failed: #{html}" unless html.include?('action="/mut"') && html.include?('title="old"') && html.include?('<input type="hidden" name="id" value="new" />')

# Bare `params: payload` captured before block reassigns `payload`:
raise "payload capture failed: #{html}" unless html.include?('action="/pay"') && html.include?('<input type="hidden" name="id" value="1" />')

# Class array preserved when binding button_to options:
raise "button_to class array failed: #{html}" unless html.include?('class="btn primary"')

# File field string keys apply identically to hidden companion and file input:
raise "string-keyed hidden companion mismatch: #{html}" unless html.include?('<input disabled="disabled" name="uploads[]" type="hidden" value="" />')
raise "string-keyed file input mismatch: #{html}" unless html.include?('<input name="uploads[]" multiple="multiple" disabled="disabled" type="file" id="files" />')

# File field class array preserved through dynamic multiple binding:
raise "file_field class array failed: #{html}" unless html.include?('class="upload compact"')

# Dynamic multipart + html enctype evaluated in source order ([true, false] -> multipart wins):
raise "multipart/enctype order failed: #{html}" unless html.include?('<form enctype="multipart/form-data" action="/mp-order"')

# Static multipart + html { id:, enctype: } evaluated in source order (["first_id", "second_enc"] -> id="first_id"):
raise "id/enctype order failed: #{html}" unless html.include?('<form id="first_id" enctype="multipart/form-data" action="/id-order"')

puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);

    // TypeScript emit of `button_to ..., params: { id: 42 }` must not call ruby-family-only `ActiveSupport.to_param`.
    let ts_app = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/btns_controller.rb",
            "class BtnsController < ApplicationController\n  def show\n  end\nend\n",
        )
        .write(
            "app/views/btns/show.html.erb",
            "<%= button_to \"Go\", \"/x\", params: { id: 42 } %>\n",
        );
    let (emitted, errors) = ts_app.emit(roundhouse::project::BuildTarget::Typescript);
    assert!(errors.is_empty(), "TypeScript emit failed: {errors:?}");
    let vh_path = emitted.join("src/view_helpers.ts");
    let content = std::fs::read_to_string(&vh_path)
        .unwrap_or_else(|e| panic!("expected src/view_helpers.ts at {}: {e}", vh_path.display()));
    assert!(
        content.contains("button_to_param_input") || content.contains("buttonToParamInput"),
        "expected button_to_param_input in src/view_helpers.ts"
    );
    assert!(
        !content.contains("ActiveSupport.to_param") && !content.contains("ActiveSupport.toParam"),
        "src/view_helpers.ts must not reference ruby-family ActiveSupport.to_param:\n{content}"
    );
}
