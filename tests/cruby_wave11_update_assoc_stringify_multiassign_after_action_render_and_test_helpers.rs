//! Wave 11 CRuby parity regression suite:
//! - `belongs_to` association keys in dynamic `update!` hashes (`**{ vm: vm }.merge(...)`)
//! - Preserving `.stringify_keys` on CRuby when `.to_h` carries symbol keys at runtime
//! - Coercing top-level rest multi-write RHS (`field, = nil`, `a, *b = nil`) via `Array.try_convert`
//! - Numbered block parameters (`_1`, `_2`) inside yield partials (`yield_partials`)
//! - Preserving non-literal keyword defaults in `test/test_helper.rb` helpers
//! - Running `after_action` inside `around_action` (Rails `ActiveSupport::Callbacks` order)
//! - Bare `__FILE__` when comparing runtime callsite `.path != __FILE__`
//! - Deduplicating repeated join hops in multi-hop `joins` chains
//! - CRuby dynamic view `render`, `ActionView::TestCase#render`/`flash`/`tag`, `turbo_stream`, and `Relation#explain`
//! - Carrying `docs/` and executable `images/` helper scripts without false secret skipping
#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn cruby_wave11_compiler_and_runtime_parity() {
    let run = emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define(version: 1) do
  create_table :vms do |t|
    t.string :name
  end
  create_table :containers do |t|
    t.integer :vm_id
    t.string :state
  end
  create_table :boards do |t|
    t.string :name
  end
  create_table :cards do |t|
    t.integer :board_id
    t.string :title
  end
  create_table :comments do |t|
    t.integer :card_id
    t.string :body
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  get "/boards/:id", to: "boards#show"
  post "/boards/:id/refuse", to: "boards#refuse"
  get "/boards/:id/inline_title", to: "boards#inline_title"
  get "/outer_after", to: "outer_after#index"
end
"#,
        )
        .write("docs/api.md", "# API Docs\n")
        .write("images/publish_credential", "#!/bin/sh\necho ok\n")
        .write("config/client.pem", "-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----\n")
        .write("config/settings.ejson", "{\"_public_key\":\"abc\"}\n")
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/models/vm.rb",
            "class Vm < ApplicationRecord\n  has_many :containers\nend\n",
        )
        .write(
            "app/models/container.rb",
            r#"class Container < ApplicationRecord
  belongs_to :vm, optional: true

  def deploy_to!(target_vm, extra = {})
    update!(**{ vm: target_vm, state: "running" }.merge(extra))
  end

  def normalize_rows(rows)
    Array(rows).map { |r| r.to_h.stringify_keys }
  end

  def first_change(entries)
    field, = entries.find { |k, _v| k == "state" }
    field
  end
end
"#,
        )
        .write(
            "app/models/board.rb",
            "class Board < ApplicationRecord\n  has_many :cards\nend\n",
        )
        .write(
            "app/models/card.rb",
            "class Card < ApplicationRecord\n  belongs_to :board\n  has_many :comments\nend\n",
        )
        .write(
            "app/models/comment.rb",
            r#"class Comment < ApplicationRecord
  belongs_to :card

  def self.for_board(board_id)
    joins(:card).joins(card: :board).where(boards: { id: board_id })
  end
end
"#,
        )
        .write(
            "app/services/callsite_probe.rb",
            r#"class CallsiteProbe
  def self.outer_path
    find_caller
  end

  def self.find_caller
    loc = caller_locations.find { |it| it.path.include?("test/") || (it.path.include?("app/") && it.path != __FILE__) }
    loc&.path
  end
end
"#,
        )
        .write(
            "app/views/shared/_toast.html.erb",
            r#"<%# locals: (kind: "notice", tag_name: :p) -%>
<<%= tag_name %> class="toast-<%= kind %>"><%= yield %></<%= tag_name %>>
"#,
        )
        .write(
            "app/views/shared/_panel.html.erb",
            r#"<%# locals: (kind: "notice", tag_name: :p, yield_body: nil) -%>
<<%= tag_name %> class="toast-<%= kind %>"><%= yield_body %></<%= tag_name %>>
"#,
        )
        .write(
            "app/views/boards/_spot.html.erb",
            r#"<%# locals: (board:, label:) -%>
<div class="spot"><%= board.name %>:<%= label %></div>
"#,
        )
        .write(
            "app/views/boards/show.html.erb",
            r##"<div id="board">
<%= render layout: "shared/toast", locals: { kind: "info" } do %><%= [ ["a", 1], ["b", 2] ].map { "#{_1}=#{_2}" }.join(",") %><% end %>
<%= render("boards/spot", **{ board: @board }.merge(@spot_opts)) %>
</div>
"##,
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  around_action :wrap_measure, only: :show
  after_action :record_after, only: :show

  def show
    @board = Board.find(params[:id])
    @spot_opts = { label: "ok" }
  end

  def refuse
    b = Board.find(params[:id])
    streams = [
      turbo_stream.replace("notice_box", partial: "boards/spot", object: b, as: :board, locals: { label: "refused" }),
      turbo_stream.replace_all(".err", html: "<span>bad</span>".html_safe),
      turbo_stream.append("raw_box", html: "<script>alert(1)</script>")
    ]
    return send(:render, turbo_stream: streams, status: :unprocessable_entity)
  end

  def inline_title
    @title = "Hello <World>"
    return send(:render, inline: "<h1><%= @title %></h1>")
  end

  private

  def wrap_measure
    @inside_around = true
    yield
  ensure
    @inside_around = false
  end

  def record_after
    response.set_header("X-Inside-Around", @inside_around ? "yes" : "no")
  end
end
"#,
        )
        .write(
            "app/controllers/outer_after_controller.rb",
            r#"class OuterAfterController < ApplicationController
  after_action :record_outer_after
  around_action :skip_without_yield

  def index
    render plain: "should-not-run"
  end

  private

  def skip_without_yield
    @inside_around = true
    render plain: "cached"
  ensure
    @inside_around = false
  end

  def record_outer_after
    response.set_header("X-Outer-After", @inside_around ? "inside" : "outside")
  end
end
"#,
        )
        .write(
            "test/test_helper.rb",
            r#"class ActiveSupport::TestCase
  def build_timed_opts(expires: 2.hours.from_now, token: nil)
    { expires: expires, token: token }
  end
end
"#,
        )
        .write(
            "test/controllers/wave11_test.rb",
            r#"require "test_helper"

class Wave11Test < ActionDispatch::IntegrationTest
  test "update! sets belongs_to via dynamic hash splat, preserves key order, and clears with nil" do
    vm = Vm.create!(name: "vm-1")
    vm2 = Vm.create!(name: "vm-2")
    c = Container.create!(state: "pending")
    c.deploy_to!(vm)
    assert_equal [vm.id, "running"], [c.reload.vm_id, c.state]
    c.deploy_to!(vm, vm_id: vm2.id)
    assert_equal vm2.id, c.reload.vm_id
    c.deploy_to!(nil, state: "stopped")
    assert_nil c.reload.vm_id
    assert_equal "stopped", c.state
  end

  test "stringify_keys, symbolize_keys!, and deep variants work on CRuby hashes" do
    c = Container.new
    rows = c.normalize_rows([{ name: "ci", column_id: 7 }])
    assert_equal [{ "name" => "ci", "column_id" => 7 }], rows
    sym_hash = { a: 1 }
    assert_equal({ a: 1 }, sym_hash.symbolize_keys!)
    assert_equal({ a: 1 }, sym_hash.deep_symbolize_keys)
    str_hash = { "a" => { "b" => 2 } }
    assert_equal({ a: { b: 2 } }, str_hash.deep_symbolize_keys)
    assert_equal({ "a" => { "b" => 2 } }, ({ a: { b: 2 } }).deep_stringify_keys)
  end

  test "top-level rest multi-write coerces nil and scalars safely without breaking named regex capture" do
    c = Container.new
    assert_nil c.first_change({ "other" => [1, 2] })
    assert_equal "state", c.first_change({ "state" => ["a", "b"] })
    x, *rest = nil
    assert_nil x
    assert_equal [], rest

    idx = /(?<word>foo)/ =~ "foo"
    assert_equal 0, idx
    assert_equal "foo", word
    miss = /(?<other>bar)/ =~ "foo"
    assert_nil miss
    assert_nil other
  end

  test "test_helper keyword helper with non-literal default keeps keywords" do
    opts = build_timed_opts(token: "abc")
    assert_equal "abc", opts[:token]
    assert opts[:expires].respond_to?(:iso8601)
  end

  test "after_action runs inside around_action and view renders numbered block params + dynamic render" do
    b = Board.create!(name: "Dev")
    get "/boards/#{b.id}"
    assert_response :ok
    assert_equal "yes", response.headers["X-Inside-Around"]
    assert_includes response.body, "a=1,b=2"
    assert_includes response.body, "Dev:ok"
  end

  test "turbo_stream builder and render turbo_stream array" do
    b = Board.create!(name: "Dev")
    post "/boards/#{b.id}/refuse"
    assert_response :unprocessable_entity
    assert_includes response.content_type, "text/vnd.turbo-stream.html"
    assert_includes response.body, '<turbo-stream action="replace" target="notice_box"><template>'
    assert_includes response.body, "Dev:refused"
    assert_includes response.body, '<turbo-stream action="replace" targets=".err"><template><span>bad</span></template></turbo-stream>'
    assert_includes response.body, '<turbo-stream action="append" target="raw_box"><template>&lt;script&gt;alert(1)&lt;/script&gt;</template></turbo-stream>'
  end

  test "caller_locations excludes relocated file via bare __FILE__" do
    path = CallsiteProbe.outer_path
    refute_nil path
    refute path.end_with?("callsite_probe.rb"), "expected caller outside callsite_probe.rb, got #{path}"
  end

  test "multi-hop joins deduplicate repeated join clauses and explain returns plan" do
    b = Board.create!(name: "Dev")
    card = Card.create!(board: b, title: "T1")
    Comment.create!(card: card, body: "hi")
    rel = Comment.for_board(b.id)
    assert_equal 1, rel.count
    plan = rel.explain
    assert_includes plan, "EXPLAIN for:"
  end

  test "after_action declared before around_action runs outside even when around does not yield" do
    get "/outer_after"
    assert_response :ok
    assert_equal "cached", response.body
    assert_equal "outside", response.headers["X-Outer-After"]
  end

  test "controller render inline populates controller assigns and escapes unsafe values" do
    b = Board.create!(name: "Dev")
    get "/boards/#{b.id}/inline_title"
    assert_response :ok
    assert_equal "<h1>Hello &lt;World&gt;</h1>", response.body
  end

  test "docs and images helper scripts are carried while private keys and ejson are excluded" do
    assert File.file?(Rails.root.join("docs/api.md"))
    assert File.file?(Rails.root.join("images/publish_credential"))
    refute File.exist?(Rails.root.join("config/client.pem"))
    refute File.exist?(Rails.root.join("config/settings.ejson"))
  end
end
"#,
        )
        .write(
            "test/helpers/wave11_view_test.rb",
            r#"require "test_helper"

class Wave11ViewTest < ActionView::TestCase
  test "ActionView::TestCase supports render layout/inline, tag builder, and flash" do
    flash[:notice] = "Saved"
    assert_equal "Saved", flash[:notice]
    out = render(layout: "shared/panel", locals: { kind: "notice", tag_name: :section }) { tag.h2("Done", id: "hdr") }
    assert_equal '<section class="toast-notice"><h2 id="hdr">Done</h2></section>', out.strip
    assert_select "section.toast-notice"
    assert_select "h2#hdr", text: "Done"

    inline_out = render inline: "<%= render layout: \"shared/panel\", locals: { kind: \"alert\" } do %>Watch out<% end %>"
    assert_includes inline_out, '<p class="toast-alert">Watch out</p>'
    assert_select "p.toast-alert", text: "Watch out"

    assert_equal "<p>Hello</p>", content_tag(:p, "Hello")
    assert_equal '<p class="note">Hi &lt;b&gt;</p>', content_tag(:p, "Hi <b>", class: "note")

    nested_attr = tag.div(title: tag.a("x", href: '" onmouseover=alert(1) '))
    refute_includes nested_attr, '" onmouseover='
    assert_includes nested_attr, "href=&quot;"

    for_loop_inline = render(inline: "<%= content_tag(:p) do %><% for n in [1, 2] do %><%= n %><% end %><% end %>")
    assert_equal "<p>12</p>", for_loop_inline

    indiff = { a: { b: 1 } }.public_send(:with_indifferent_access)
    assert_equal 1, indiff.public_send(:deep_stringify_keys)[:a][:b]
    assert_equal({ a: { b: 1 } }, indiff.public_send(:deep_symbolize_keys))

    escaped_block = render(layout: "shared/panel", locals: { kind: "info" }) { "<script>x</script>" }
    assert_includes escaped_block, "&lt;script&gt;x&lt;/script&gt;"
    refute_includes escaped_block, "<script>"

    escaped_inline = render(inline: "<p><%= value %></p>", locals: { value: "<b>xss</b>" })
    assert_equal "<p>&lt;b&gt;xss&lt;/b&gt;</p>", escaped_inline

    nested_inline = render(inline: "before<%= render(inline: \"mid\") %>after")
    assert_equal "beforemidafter", nested_inline

    b1 = Board.create!(name: "Alpha")
    b2 = Board.create!(name: "Beta")
    obj_out = render(partial: "boards/spot", object: b1, as: :board, locals: { label: "one" })
    assert_includes obj_out, "Alpha:one"
    coll_out = render(partial: "boards/spot", collection: [b1, b2], as: :board, locals: { label: "all" })
    assert_includes coll_out, "Alpha:all"
    assert_includes coll_out, "Beta:all"
  end
end
"#,
        )
        .run_tests(&[
            "test/models/wave11_test.rb",
            "test/helpers/wave11_view_test.rb",
        ]);

    run.assert_passes();
}
