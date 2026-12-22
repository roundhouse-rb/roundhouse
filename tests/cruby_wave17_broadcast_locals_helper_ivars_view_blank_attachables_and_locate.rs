//! End-to-end tests for Wave 17 fixes:
//! 1. `render_locals_keys` scans model/controller/library `broadcast_*_to` and
//!    receiver-qualified `render` calls so partials rendered with `locals:`
//!    only via broadcasts (e.g. `locals: { container: self }`) include those
//!    locals in their parameter list and never collide with sibling partial
//!    methods.
//! 2. `collect_ivar_reads` collects `LValue::Ivar` writes (`Assign`, `OpAssign`,
//!    `MultiAssign`) so helper memoization (`@pending_count ||= ...`) routes
//!    through `ActionController::Current.controller` per request instead of
//!    caching on the helper module forever across requests.
//! 3. `stamp_view_string_locals` + `predicates::rewrite_predicates` lowers
//!    `.present?` / `.blank?` on captured layout strings (`decision = yield`)
//!    via `ActiveSupport.present?` / `ActiveSupport.blank?`, so whitespace-only
//!    yielded blocks evaluate as blank.
//! 4. `attachables_grep` preserves document order from `attachable_ids` (not
//!    SQL primary-key order), skips SQL on empty lists, and parenthesizes its
//!    `Let` expression when chained as a receiver.
//! 5. `apply_attachable_locate` includes `ActiveStorage::Blob` whenever the
//!    schema has `active_storage_blobs`, so `ActionText::Attachment#attachable`
//!    resolves blob attachments even when no app model includes
//!    `ActionText::Attachable`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA_APPEND: &str = r#"
  create_table "active_storage_blobs", force: :cascade do |t|
    t.string "key", null: false
    t.string "filename", null: false
    t.string "content_type"
    t.text "metadata"
    t.string "service_name", null: false
    t.bigint "byte_size", null: false
    t.string "checksum"
    t.datetime "created_at", null: false
  end

  create_table "action_text_rich_texts", force: :cascade do |t|
    t.string "name", null: false
    t.text "body"
    t.string "record_type", null: false
    t.bigint "record_id", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
"#;

const WIDGET_MODEL: &str = r##"class Article < ApplicationRecord
  has_many :comments, dependent: :destroy
  has_rich_text :content

  validates :title, presence: true
  validates :body, presence: true, length: { minimum: 10 }

  def broadcast_replace_later_to(*args, **kwargs)
    [args, kwargs]
  end

  def announce_signal
    broadcast_replace_later_to [self, :heartbeat],
      target: "signal_#{id}",
      partial: "articles/signal",
      locals: { container: self, unused_broadcast_local: 1 }
  end

  def ordered_comment_bodies
    comments = content.body.attachables.grep(Comment)
    comments.map { |c| c.body.to_s }
  end
end
"##;

const SIGNAL_PARTIAL: &str = r##"<% row = local_assigns[:row] || container&.title %>
<span class="signal"><%= row %></span>
"##;

const SIBLING_CONTAINER_PARTIAL: &str = r##"<div class="container"><%= a %><%= b %></div>
"##;

const FRAME_PARTIAL: &str = r##"<% decision = yield %>
<div class="frame"><% if decision.present? %><section class="side"><%= decision %></section><% end %></div>
"##;

const PAGE_VIEW: &str = r##"<%= render "articles/signal", row: @row %>
<span class="memo-count"><%= pending_articles_count %></span>
<%= render layout: "articles/frame" do %>
  <% if @show_side %>
    <p>Side action</p>
  <% end %>
<% end %>
"##;

const HELPER_SRC: &str = r##"module ArticlesHelper
  def pending_articles_count
    @pending_articles_count ||= Article.count
  end
end
"##;

const CONTROLLER_SRC: &str = r##"class Wave17PagesController < ApplicationController
  def show
    @row = params[:row].to_s
    @show_side = params[:show_side] == "1"
    render template: "articles/wave17_page"
  end
end
"##;

#[test]
fn cruby_wave17_all_fixes_end_to_end() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "\nend\n",
            &format!("{SCHEMA_APPEND}\nend\n"),
        )
        .write("app/models/article.rb", WIDGET_MODEL)
        .write("app/helpers/articles_helper.rb", HELPER_SRC)
        .write("app/views/articles/_signal.html.erb", SIGNAL_PARTIAL)
        .write("app/views/articles/_container.html.erb", SIBLING_CONTAINER_PARTIAL)
        .write("app/views/articles/_frame.html.erb", FRAME_PARTIAL)
        .write("app/views/articles/wave17_page.html.erb", PAGE_VIEW)
        .write("app/controllers/wave17_pages_controller.rb", CONTROLLER_SRC)
        .edit(
            "config/routes.rb",
            "Rails.application.routes.draw do\n",
            "Rails.application.routes.draw do\n  get \"/wave17_pages\", to: \"wave17_pages#show\"\n",
        )
        .run_ruby(
            r##"
require_relative "app/controllers/wave17_pages_controller"

# 1. Broadcast-only local (`container`) is on Views::Articles.signal signature
#    and does not collide with sibling Views::Articles.container(a, b).
a1 = Article.create!(title: "Alpha", body: "long enough body 1")
sig_params = Views::Articles.method(:signal).parameters.map(&:last)
raise "expected :container in Views::Articles.signal params, got: #{sig_params.inspect}" unless sig_params.include?(:container) && sig_params.include?(:row)
raise "unused broadcast local should not pollute Views::Articles.signal params: #{sig_params.inspect}" if sig_params.include?(:unused_broadcast_local)
call_with = ->(locals) {
  args = sig_params.map { |p| locals[p] }
  Views::Articles.signal(*args)
}
rendered_from_container = call_with.call({ container: a1 })
raise "expected Alpha in signal partial, got: #{rendered_from_container}" unless rendered_from_container.include?("<span class=\"signal\">Alpha</span>")
rendered_from_row = call_with.call({ row: "ExplicitRow" })
raise "expected ExplicitRow in signal partial, got: #{rendered_from_row}" unless rendered_from_row.include?("<span class=\"signal\">ExplicitRow</span>")

# 2. Helper memoized ivar (`@pending_articles_count ||= Article.count`) is
#    per-controller request, NOT leaked on ArticlesHelper across requests.
ctrl1 = Wave17PagesController.new
ctrl1.params = { "row" => "R1", "show_side" => "0" }
ActionController::Current.controller = ctrl1
ctrl1.show
html1 = ctrl1.response_body.to_s
raise "expected count 1 on first request, got: #{html1}" unless html1.include?("<span class=\"memo-count\">1</span>")

# 3. Whitespace-only layout yield evaluates `decision.present?` as false.
raise "expected no .side section for whitespace-only yield, got: #{html1}" if html1.include?("class=\"side\"")

# Second request after creating a second Article and enabling side content:
a2 = Article.create!(title: "Beta", body: "long enough body 2")
ctrl2 = Wave17PagesController.new
ctrl2.params = { "row" => "R2", "show_side" => "1" }
ActionController::Current.controller = ctrl2
ctrl2.show
html2 = ctrl2.response_body.to_s
raise "expected updated count 2 on second request (no stale helper ivar), got: #{html2}" unless html2.include?("<span class=\"memo-count\">2</span>")
raise "expected .side section when yield has non-blank markup, got: #{html2}" unless html2.include?("<section class=\"side\">")

# 4. attachables.grep(Comment) preserves document order (reverse of SQL PK order)
#    and returns [] when empty.
c1 = Comment.create!(article: a1, commenter: "Ada", body: "first_comment")
c2 = Comment.create!(article: a1, commenter: "Lin", body: "second_comment")
c_sgid1 = ActionText::SignedGlobalId.generate("Comment", c1.id)
c_sgid2 = ActionText::SignedGlobalId.generate("Comment", c2.id)
a1.content = %(<p>Comments</p><action-text-attachment sgid="#{c_sgid2}"></action-text-attachment><action-text-attachment sgid="#{c_sgid1}"></action-text-attachment>)
a1.save!
bodies = a1.reload.ordered_comment_bodies
raise "expected document order [second_comment, first_comment], got: #{bodies.inspect}" unless bodies == ["second_comment", "first_comment"]

a2.content = "<p>No files</p>"
a2.save!
raise "expected empty attachables array, got: #{a2.reload.ordered_comment_bodies.inspect}" unless a2.reload.ordered_comment_bodies == []

# 5. ActionText::Attachment.from_node(node).attachable locates ActiveStorage::Blob
#    via generated ActionText::Attachable.locate("ActiveStorage::Blob", id)
#    and supports Fragment#update removal by filename.
b_first_id = ActiveRecord.adapter.insert("active_storage_blobs", {
  "key" => "w17_k1",
  "filename" => "first_uploaded.pdf",
  "content_type" => "application/pdf",
  "metadata" => "{}",
  "service_name" => "local",
  "byte_size" => 10,
  "checksum" => "c1",
  "created_at" => "2026-12-20 00:00:00"
})
b_second_id = ActiveRecord.adapter.insert("active_storage_blobs", {
  "key" => "w17_k2",
  "filename" => "second_uploaded.png",
  "content_type" => "image/png",
  "metadata" => "{}",
  "service_name" => "local",
  "byte_size" => 20,
  "checksum" => "c2",
  "created_at" => "2026-12-20 00:00:00"
})
blob1 = ActiveStorage::Blob.find(b_first_id)
blob2 = ActiveStorage::Blob.find(b_second_id)

sgid1 = ActionText::SignedGlobalId.generate("ActiveStorage::Blob", blob1.id)
sgid2 = ActionText::SignedGlobalId.generate("ActiveStorage::Blob", blob2.id)
html_attachments = %(<p>Check</p><action-text-attachment sgid="#{sgid2}" filename="second_uploaded.png"></action-text-attachment><action-text-attachment sgid="#{sgid1}" filename="first_uploaded.pdf"></action-text-attachment>)
a1.content = html_attachments
a1.save!

stripped = ActionText::Fragment.wrap(a1.content.body.to_html).update do |source|
  source.css(ActionText::Attachment.tag_name).each do |node|
    att = ActionText::Attachment.from_node(node).attachable
    raise "expected ActiveStorage::Blob from ActionText::Attachment#attachable, got: #{att.class}" unless att.is_a?(ActiveStorage::Blob)
    node.remove if att.filename.to_s == "second_uploaded.png"
  end
end.to_html
a1.content = stripped
a1.save!
remaining_ids = a1.reload.content.body.attachable_ids("ActiveStorage::Blob")
raise "expected only [#{blob1.id}] after remove, got: #{remaining_ids.inspect}" unless remaining_ids == [blob1.id]

puts "wave17_all_ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "wave17_all_ok\n");
}
