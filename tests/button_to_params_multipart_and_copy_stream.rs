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
raise "missing path hidden input: #{html_editor}" unless html_editor.include?('<input type="hidden" name="path" value="index.html" autocomplete="off" />')
raise "unexpected token input for editor: #{html_editor}" if html_editor.include?('name="token"')

html_token = Views::Sites.edit(false, false, ["docs/guide.html"], "tok_secret")
raise "missing path input: #{html_token}" unless html_token.include?('<input type="hidden" name="path" value="docs/guide.html" autocomplete="off" />')
raise "missing token input: #{html_token}" unless html_token.include?('<input type="hidden" name="token" value="tok_secret" autocomplete="off" />')

# Nested hash, array, and nil params.
raise "missing nested a[b]: #{html_editor}" unless html_editor.include?('<input type="hidden" name="a[b]" value="1" autocomplete="off" />')
raise "missing tags[] x: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="x" autocomplete="off" />')
raise "missing tags[] y: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="y" autocomplete="off" />')
raise "missing nil empty: #{html_editor}" unless html_editor.include?('<input type="hidden" name="empty" autocomplete="off" />')

# Block button_to evaluates params: before the block body (queue.shift -> id="first_id", label="second_label").
raise "block button_to eval order wrong: #{html_editor}" unless html_editor.include?('>second_label</button>') && html_editor.include?('<input type="hidden" name="id" value="first_id" autocomplete="off" />')

# SafeString attribute-quote escaping and to_param conversion in button_to_params_inputs, button_to, and button_to_html.
safe_breakout = ActionView::ViewHelpers.raw('" data-extra="x')
escaped_params = ActionView::ViewHelpers.button_to_params_inputs({ safe_breakout => safe_breakout })
raise "SafeString quote breakout in params: #{escaped_params}" if escaped_params.include?('data-extra="x"')
raise "missing &quot; escape: #{escaped_params}" unless escaped_params.include?('name="&quot; data-extra=&quot;x" value="&quot; data-extra=&quot;x"')

slug_obj = Struct.new(:slug) do
  def to_param; slug; end
  def to_s; "Display name"; end
end.new("user-slug")
slug_params = ActionView::ViewHelpers.button_to_params_inputs({ user: slug_obj })
raise "expected to_param value user-slug, got: #{slug_params}" unless slug_params.include?('value="user-slug"')

rt_btn = ActionView::ViewHelpers.button_to("Go", "/go", { params: { k: "v" } })
raise "runtime button_to leaked params attr: #{rt_btn}" if rt_btn.include?("params=")
raise "runtime button_to missing hidden input: #{rt_btn}" unless rt_btn.include?('<input type="hidden" name="k" value="v" autocomplete="off" />')

rt_btn_html = SitesHelper.dynamic_button("/go", { params: { k: "v" } })
raise "runtime button_to_html leaked params attr: #{rt_btn_html}" if rt_btn_html.include?("params=")
raise "runtime button_to_html missing hidden input: #{rt_btn_html}" unless rt_btn_html.include?('<input type="hidden" name="k" value="v" autocomplete="off" />')

helper_queue = ["h_id", "h_label"]
helper_btn = SitesHelper.ordered_helper_button("/go", helper_queue)
raise "helper block button_to eval order wrong: #{helper_btn}" unless helper_btn.include?('>h_label</button>') && helper_btn.include?('<input type="hidden" name="id" value="h_id" autocomplete="off" />')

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
