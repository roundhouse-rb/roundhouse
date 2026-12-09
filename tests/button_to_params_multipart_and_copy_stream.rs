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
<%= form_with url: site_files_path, multipart: true do |f| %>
  <input type="file" name="files[]" multiple required>
  <%= f.text_field :dir %>
  <%= f.submit "Enviar" %>
<% end %>
<%= form_with url: sites_path do |f| %>
  <%= f.file_field :files, multiple: true, include_hidden: false %>
  <%= f.file_field :extras, multiple: true, include_hidden: true %>
  <%= f.submit "Publicar" %>
<% end %>
"#;
    let copier = r#"
class FileCopier
  def self.copy_to_file(io, dst_path)
    io.rewind if io.respond_to?(:rewind)
    File.open(dst_path, "wb") { |out| IO.copy_stream(io, out) }
  end
end
"#;
    let run = emit_and_run::empty_app()
        .write("config/routes.rb", routes)
        .write("app/controllers/sites_controller.rb", controller)
        .write("app/views/sites/edit.html.erb", view)
        .write("app/models/file_copier.rb", copier)
        .run_ruby(
            r#"
require "tmpdir"

html_editor = Views::Sites.edit(true, ["index.html"], "tok_secret")
raise "must not emit params attr on button: #{html_editor}" if html_editor.include?("params=")
raise "missing path hidden input: #{html_editor}" unless html_editor.include?('<input type="hidden" name="path" value="index.html" autocomplete="off" />')
raise "unexpected token input for editor: #{html_editor}" if html_editor.include?('name="token"')

html_token = Views::Sites.edit(false, ["docs/guide.html"], "tok_secret")
raise "missing path input: #{html_token}" unless html_token.include?('<input type="hidden" name="path" value="docs/guide.html" autocomplete="off" />')
raise "missing token input: #{html_token}" unless html_token.include?('<input type="hidden" name="token" value="tok_secret" autocomplete="off" />')

# Nested hash, array, and nil params.
raise "missing nested a[b]: #{html_editor}" unless html_editor.include?('<input type="hidden" name="a[b]" value="1" autocomplete="off" />')
raise "missing tags[] x: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="x" autocomplete="off" />')
raise "missing tags[] y: #{html_editor}" unless html_editor.include?('<input type="hidden" name="tags[]" value="y" autocomplete="off" />')
raise "missing nil empty: #{html_editor}" unless html_editor.include?('<input type="hidden" name="empty" autocomplete="off" />')

# form_with multipart: true emits enctype="multipart/form-data" even with raw <input type="file">.
multipart_count = html_editor.scan('enctype="multipart/form-data"').size
raise "expected 2 multipart forms (explicit + file_field), got #{multipart_count}: #{html_editor}" unless multipart_count == 2

# file_field :files, multiple: true, include_hidden: false emits name="files[]" without include_hidden attr or hidden input.
raise "missing files[] on multiple file_field: #{html_editor}" unless html_editor.include?('name="files[]"')
raise "must not emit include_hidden attr: #{html_editor}" if html_editor.include?('include_hidden=')
raise "must not emit hidden input for files[]: #{html_editor}" if html_editor.include?('name="files[]" type="hidden"')

# file_field :extras, multiple: true, include_hidden: true prepends the hidden input and drops include_hidden attr.
raise "missing hidden input for extras[]: #{html_editor}" unless html_editor.include?('<input name="extras[]" type="hidden" value="" />')
raise "missing file input for extras[]: #{html_editor}" unless html_editor.include?('<input multiple="multiple" type="file" name="extras[]" id="extras" />')

# IO.copy_stream works with ActionDispatch::Http::UploadedFile (including binary NUL bytes) and StringIO.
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
end

puts "OK"
"#,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}
