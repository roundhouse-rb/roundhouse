//! Wave 14 CRuby compiler & runtime parity regressions:
//! - Strict-locals `<%# locals: (...) %>` expression defaults (e.g. `persist: kind.to_s == "alert"`)
//! - Keeping strict-locals parameters separate from same-named `@ivar` reads (including yield-specialized partials)
//! - `has_one` `build_*` / `create_*` / `create_*!` inverse seating before callbacks and save
//! - `broadcasts_refreshes` and `broadcasts_refreshes_to` (symbol and lambda) with `broadcast_refresh_later_to`
//! - `lambda` / `proc` named `&block` parameter ingestion and emission
//! - Preserving `ActionText::RichText#blank?` / `#present?` dynamic dispatch (not constant-folded to `false`)
//! - `Dir.mktmpdir` / `Dir.chdir` with block returning the block's type (so `result[:status].success?` is not inquiry-folded)
//! - `has_one_attached` `record.<attr> = nil` purge staging in `attachment_changes` and on save
//! - `Rails::MemoryStore` expiry honoring `travel` (`Time.now.to_f`)
//! - Nokogiri-backed `TestBase::TurboStreamElement#at_css` / `#css` / `#text`
//! - Integration `RequestDispatch` bracketed param key expansion (`"inbox[note]"`) and `request.format` negotiation
//! - `ActiveRecord::Transaction#after_commit` block form, `Notifications::Event#duration` from start/end, and rescuable exception status codes in `process_action.action_controller`

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave14_all_fixes_end_to_end() {
    let run = emit_and_run::empty_app()
        .write(
            "config/application.rb",
            "module Wave14App\n  class Application < Rails::Application\n  end\nend\n",
        )
        .write(
            "config/environments/test.rb",
            r#"Rails.application.configure do
  config.action_dispatch.show_exceptions = :rescuable
end
"#,
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :boards do |t|
    t.string :name
    t.string :visibility, default: "public"
    t.text :usage
    t.integer :parent_card_id
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :cards do |t|
    t.integer :board_id, null: false
    t.string :title
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :board_members do |t|
    t.integer :board_id, null: false
    t.string :email, null: false
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :notes do |t|
    t.string :title
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :judges do |t|
    t.string :name
    t.datetime :created_at
    t.datetime :updated_at
  end

  create_table :action_text_rich_texts do |t|
    t.string :name, null: false
    t.text :body
    t.string :record_type, null: false
    t.integer :record_id, null: false
    t.datetime :created_at, null: false
    t.datetime :updated_at, null: false
  end

  create_table :active_storage_blobs do |t|
    t.string :key, null: false
    t.string :filename, null: false
    t.string :content_type
    t.text :metadata
    t.string :service_name, null: false
    t.bigint :byte_size, null: false
    t.string :checksum
    t.datetime :created_at, null: false
  end

  create_table :active_storage_attachments do |t|
    t.string :name, null: false
    t.string :record_type, null: false
    t.integer :record_id, null: false
    t.integer :blob_id, null: false
    t.datetime :created_at, null: false
  end

  create_table :active_storage_variant_records do |t|
    t.integer :blob_id, null: false
    t.string :variation_digest, null: false
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  belongs_to :parent_card, class_name: "Card", optional: true, inverse_of: :subboard
  has_many :cards, dependent: :destroy
  has_many :members, class_name: "BoardMember", dependent: :destroy

  broadcasts_refreshes

  before_save :inherit_usage, if: :subboard?

  def subboard?
    parent_card_id.present?
  end

  def access_root
    board = self
    seen = Set[id]
    while board.subboard? && (parent = board.parent_card&.board) && seen.add?(parent.id)
      board = parent
    end
    board
  end

  def private?
    access_root.visibility == "private"
  end

  private

  def inherit_usage
    own = self[:usage]
    self.usage = nil if own.blank? || own == parent_card&.board&.usage
  end
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board
  has_one :subboard, class_name: "Board", foreign_key: :parent_card_id, inverse_of: :parent_card

  broadcasts_refreshes
  broadcasts_refreshes_to :board
  broadcasts_refreshes_to ->(card) { [ card.board, :panel ] }
end
"#,
        )
        .write(
            "app/models/board_member.rb",
            r#"class BoardMember < ApplicationRecord
  belongs_to :board
  broadcasts_refreshes_to :board
end
"#,
        )
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  has_rich_text :content
end
"#,
        )
        .write(
            "app/models/judge.rb",
            r#"class Judge < ApplicationRecord
  has_one_attached :face_image
end
"#,
        )
        .write(
            "app/models/span_tracer.rb",
            r#"class SpanTracer
  def self.span(name)
    yield(name)
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/panel", to: "panels#index", as: :panel
  get "/items", to: "items#index", as: :items
  post "/inbox/comment", to: "inboxes#comment", as: :inbox_comment
  get "/inboxes/:id", to: "inboxes#show", as: :inbox_item
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/panels_controller.rb",
            r#"class PanelsController < ApplicationController
  def index
    @filter = params[:filter].presence
    @modelo = params[:modelo].presence
    if request.get? && request.format.html?
      render :index
    else
      render json: { format: request.format.symbol.to_s, method: request.request_method, html: request.format.html? }
    end
  end
end
"#,
        )
        .write(
            "app/controllers/items_controller.rb",
            r#"class ItemsController < ApplicationController
  def index
    render plain: "ok"
  end
end
"#,
        )
        .write(
            "app/controllers/inboxes_controller.rb",
            r#"class InboxesController < ApplicationController
  def comment
    inbox = params.expect(inbox: [ :note, tags: [] ])
    render json: { note: inbox[:note], tags: inbox[:tags] }
  end

  def show
    card = Card.find(params[:id])
    render json: { id: card.id }
  end
end
"#,
        )
        .write(
            "app/views/layouts/application.html.erb",
            "<!DOCTYPE html><html><body><%= yield %></body></html>\n",
        )
        .write(
            "app/views/shared/_toast.html.erb",
            r#"<%# locals: (kind: "notice", persist: kind.to_s == "alert") -%>
<%= content_tag :p, class: [ "flash", "flash-#{kind}", { "flash-persist": persist } ] do %><%= yield %><% end %>
"#,
        )
        .write(
            "app/views/lists/_list.html.erb",
            r#"<%# locals: (url:, filter: nil) -%>
<div class="list-wrap" data-filter-id="<%= filter && filter[:id] %>"><%= yield %></div>
"#,
        )
        .write(
            "app/views/panels/index.html.erb",
            r#"<%= render layout: "lists/list", locals: { url: "/panel", filter: { id: "loop_filters" } } do %>
  <nav class="view-switch">
    <%= link_to "Lista", items_path(filter: @filter, modelo: @modelo) %>
  </nav>
<% end %>
<%= render layout: "shared/toast", locals: { kind: "notice" } do %>Saved<% end %>
<%= render layout: "shared/toast", locals: { kind: "alert" } do %>Failed<% end %>
"#,
        )
        .write(
            "test/models/wave14_test.rb",
            r##"require "test_helper"
require "open3"
require "tmpdir"

class Wave14Test < ActionDispatch::IntegrationTest
  def run_script
    Dir.mktmpdir do |dir|
      out, err, status = Open3.capture3("ruby", "-e", "puts 'hello'")
      { stdout: out, stderr: err, status: status, outputs: { "dir" => dir } }
    end
  end

  test "strict-locals expression default and ivar/strict-local separation render correctly" do
    get "/panel", params: { modelo: "v360-build" }
    assert_response :success
    assert_select "p.flash.flash-notice:not(.flash-persist)", text: "Saved"
    assert_select "p.flash.flash-alert.flash-persist", text: "Failed"
    assert_select ".list-wrap[data-filter-id='loop_filters']"
    assert_select ".view-switch a[href='/items?modelo=v360-build']", text: "Lista"
  end

  test "has_one create! seats inverse before callbacks so nested subboards see live root" do
    root = Board.create!(name: "Root", usage: "Root usage")
    sub = root.cards.create!(title: "Epic").create_subboard!(name: "Sub")
    nested = sub.cards.create!(title: "Item").create_subboard!(name: "Nested")

    root.update!(visibility: "private", usage: "Updated usage")
    assert nested.private?
    assert_equal root, nested.access_root

    sub.update!(usage: "Updated usage")
    assert_nil sub.reload[:usage]
  end

  test "broadcasts_refreshes and broadcasts_refreshes_to fire on commit and TurboStreamElement supports at_css" do
    board = Board.create!(name: "Esteira")
    member_streams = capture_turbo_stream_broadcasts(board) do
      perform_enqueued_jobs { board.members.create!(email: "ana@example.com") }
    end
    assert_equal %w[refresh], member_streams.map { |s| s["action"] }.uniq

    panel_streams = capture_turbo_stream_broadcasts([ board, :panel ]) do
      perform_enqueued_jobs { board.cards.create!(title: "Task") }
    end
    assert_equal %w[refresh], panel_streams.map { |s| s["action"] }.uniq

    rendered = capture_turbo_stream_broadcasts([ board, :signal ]) do
      Turbo::StreamsChannel.broadcast_replace_to(
        Turbo::Streams::StreamName.stream_name_from([ board, :signal ]),
        target: "row_1",
        html: '<div id="row_1"><span data-fact="session"><strong>rodando</strong></span></div>'
      )
    end
    assert_equal "replace", rendered.first["action"]
    assert_equal "row_1", rendered.first["target"]
    assert_equal "rodando", rendered.first.at_css("template #row_1 [data-fact=session] strong").text
  end

  test "lambda and proc preserve named &block parameters" do
    orig = SpanTracer.method(:span)
    seen = []
    recording = lambda do |name, &block|
      seen << name
      orig.call(name, &block)
    end
    result = recording.call(:decision) { |n| "done:#{n}" }
    assert_equal "done:decision", result
    assert_equal [ :decision ], seen
  end

  test "ActionText::RichText#blank? and #present? stay dynamic" do
    note = Note.create!(title: "N", content: "Primeiro")
    rt = note.content
    assert_equal "Primeiro", rt.to_plain_text
    refute rt.blank?
    rt.body = ""
    assert rt.blank?
  end

  test "Dir.mktmpdir with block returns block type so Process::Status#success? runs" do
    result = run_script
    assert result[:status].success?, result[:stderr]
    assert_equal "hello\n", result[:stdout]
  end

  test "Rails.cache MemoryStore respects travel for expires_in" do
    Rails.cache.clear
    Rails.cache.write("wave14_ttl", "cached", expires_in: 5.minutes)
    travel 4.minutes do
      assert_equal "cached", Rails.cache.read("wave14_ttl")
    end
    travel 6.minutes do
      assert_nil Rails.cache.read("wave14_ttl")
    end
  end

  test "has_one_attached nil assignment stages purge in attachment_changes and purges on save" do
    judge = Judge.create!(name: "J1")
    blob = ActiveStorage::Blob.create_and_upload!(
      io: StringIO.new("\x89PNG\r\n\x1a\n" + "0" * 32),
      filename: "face.png",
      content_type: "image/png"
    )
    judge.face_image = blob
    assert judge.attachment_changes.key?("face_image")
    # Reading the attachment proxy (e.g., in before_validation / validate) moves
    # @face_image_pending into the proxy's @staged slot; attachment_changes must
    # still report the staged blob until save consumes it.
    assert judge.face_image.attached?
    assert judge.attachment_changes.key?("face_image")
    assert_equal blob, judge.attachment_changes["face_image"]
    judge.save!
    refute judge.attachment_changes.key?("face_image")
    assert judge.reload.face_image.attached?

    judge.face_image = nil
    assert judge.attachment_changes.key?("face_image")
    judge.save!
    refute judge.reload.face_image.attached?

    blob2 = ActiveStorage::Blob.create_and_upload!(
      io: StringIO.new("\x89PNG\r\n\x1a\n" + "1" * 32),
      filename: "face2.png",
      content_type: "image/png"
    )
    judge.face_image = nil
    judge.face_image.attach(blob2)
    judge.save!
    assert judge.reload.face_image.attached?
    assert_equal "face2.png", judge.face_image.filename.to_s
  end

  test "RequestDispatch expands bracketed params, negotiates request.format, and instruments status/duration" do
    post "/inbox/comment", params: { "inbox[note]" => "Oi", "inbox[tags][]" => [ "a", "b" ] }
    assert_response :success
    assert_equal "Oi", response.parsed_body["note"]
    assert_equal [ "a", "b" ], response.parsed_body["tags"]

    get "/panel", headers: { "Accept" => "application/json" }
    assert_response :success
    assert_equal "json", response.parsed_body["format"]
    assert_equal false, response.parsed_body["html"]

    head "/panel"
    assert_response :success

    statuses = []
    cb = ->(event) { statuses << event.payload[:status] }
    ActiveSupport::Notifications.subscribed(cb, "process_action.action_controller") do
      get "/inboxes/999999"
      assert_response :not_found
      post "/inbox/comment"
      assert_response :bad_request
    end
    assert_equal [ 404, 400 ], statuses

    ev = ActiveSupport::Notifications::Event.new("sql.active_record", 0, 0.8, "id", { sql: "BEGIN" })
    assert (ev.duration - 800.0).abs < 0.01, "expected 800ms, got #{ev.duration}"

    ran = []
    Board.transaction do
      ActiveRecord::Base.connection.current_transaction.after_commit { ran << :committed }
      assert_equal [], ran
    end
    assert_equal [ :committed ], ran
  end
end
"##,
        )
        .run_tests(&["test/models/wave14_test.rb"]);

    run.assert_passes();
}
