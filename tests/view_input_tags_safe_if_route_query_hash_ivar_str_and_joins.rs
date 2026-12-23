//! End-to-end integration test covering:
//! 1. Bare `<input>` FormTagHelper methods (`number_field_tag`, `search_field_tag`,
//!    `date_field_tag`, `text_field_tag`, `file_field_tag`, etc.) qualified to
//!    `ActionView::ViewHelpers` and rendered unescaped.
//! 2. Conditional (`if` / ternary / `case`) expressions whose branches are all
//!    HTML-safe helper calls (or nil / "") rendered unescaped without leaking
//!    `&lt;span`.
//! 3. Trailing positional query-options Hash on route helpers in views
//!    (`link_to`, `form_with`, `button_to`), lowered to `+ RouteHelpers.query_suffix(...)`
//!    without projecting the options Hash through `.id`.
//! 4. Controller ivar typed as `String` whose name collides with a model (`@tag`
//!    with a `Tag` model) kept as `String` in the view rather than projected to `.id`.
//! 5. Dynamic `Relation#joins(:assoc)` / `left_joins(:assoc)` resolving via
//!    synthesized `Model._join_tail(assoc)` when the receiver model wasn't
//!    statically known at transpile time.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn view_input_tags_safe_if_route_query_hash_ivar_str_and_joins() {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema.define do
  create_table "boards", force: :cascade do |t|
    t.string "name"
  end
  create_table "cards", force: :cascade do |t|
    t.integer "board_id"
    t.string "title"
  end
  create_table "tags", force: :cascade do |t|
    t.string "name"
  end
  create_table "taggings", force: :cascade do |t|
    t.integer "board_id"
    t.integer "tag_id"
  end
  create_table "notes", force: :cascade do |t|
    t.integer "notable_id"
    t.string "notable_type"
    t.string "body"
  end
  create_table "scoped_items", force: :cascade do |t|
    t.integer "board_id"
    t.boolean "active", default: true, null: false
  end
end
"#,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :workstreams, controller: :workstreams, param: :tag, only: %i[show]
  resources :tags, only: %i[show]
  resources :settings_tags, only: %i[index] do
    member do
      patch :properties
    end
  end
  get "/top(/:length)", to: "demos#inputs", as: :top
  get "/demo_inputs", to: "demos#inputs"
end
"#,
        )
        .write(
            "app/models/board.rb",
            r#"class Board < ApplicationRecord
  has_many :cards
  has_many :taggings
  has_many :tags, through: :taggings
  has_many :active_tags, -> { where(name: "active") }, through: :taggings, source: :tag
  has_one :primary_tagging, class_name: "Tagging"
  has_one :featured_tag, through: :primary_tagging, source: :tag
  has_many :notes, as: :notable
  has_many :scoped_items
end
"#,
        )
        .write(
            "app/models/current.rb",
            r#"class Current < ActiveSupport::CurrentAttributes
  attribute :only_active #: bool
end
"#,
        )
        .write(
            "app/models/scoped_item.rb",
            r#"class ScopedItem < ApplicationRecord
  belongs_to :board
  default_scope { where(active: true) if Current.only_active }
end
"#,
        )
        .write(
            "app/models/tagging.rb",
            r#"class Tagging < ApplicationRecord
  belongs_to :board
  belongs_to :tag
end
"#,
        )
        .write(
            "app/models/note.rb",
            r#"class Note < ApplicationRecord
  belongs_to :notable, polymorphic: true
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board
end
"#,
        )
        .write(
            "app/models/tag.rb",
            r#"class Tag < ApplicationRecord
  def self.normalize(raw)
    raw.to_s.strip.downcase
  end
end
"#,
        )
        .write(
            "app/helpers/badges_helper.rb",
            r#"module BadgesHelper
  def state_badge(kind, label)
    tag.span(class: ["badge", "is-#{kind}"]) do
      safe_join([tag.span(class: "dot"), tag.span(label)])
    end
  end

  def live_badge(label)
    state_badge("online", label)
  end

  def echo(&block)
    block.call
  end

  def label_from(options)
    options[:label]
  end

  def message_tag(msg, &block)
    tag.div(id: "msg_#{msg}") { yield }
  rescue StandardError
    ""
  end
end
"#,
        )
        .write(
            "app/controllers/demos_controller.rb",
            r#"class DemosController < ApplicationController
  helper_method :back_params

  def inputs
    @live = params[:live] == "1"
    @days = 7
    @length = "7"
    @back = { q: "rust" }
    @entry_name = "roundhouse"
    render :inputs
  end

  def self.boards_with_cards_for(rel)
    rel.joins(:cards).distinct.order(:id).to_a
  end

  def self.boards_left_joined(rel)
    rel.left_joins(:cards).distinct.order(:id).to_a
  end

  def self.boards_joins_then_left_joins(rel)
    rel.joins(:cards).left_joins(:cards).distinct.order(:id).to_a
  end

  def self.boards_left_joined_tags(rel)
    rel.left_joins(:tags).distinct.order(:id).to_a
  end

  def self.boards_joined_notes(rel)
    rel.joins(:notes).distinct.order(:id).to_a
  end

  def self.boards_joined_scoped_items(rel)
    rel.joins(:scoped_items).distinct.order(:id).to_a
  end

  private

  def back_params
    { q: "ruby" }
  end
end
"#,
        )
        .write(
            "app/views/demos/inputs.html.erb",
            r#"<div id="inputs">
  <%= number_field_tag :days, @days, min: 1, max: 30, step: 1 %>
  <%= search_field_tag :q, "abc", placeholder: "Search" %>
  <%= date_field_tag :since, "2026-01-01" %>
  <%= file_field_tag :avatar, accept: "image/png" %>
  <div id="badge"><%= @live ? live_badge("Live") : state_badge("none", "Offline") %></div>
  <div id="opt-badge"><%= state_badge("ok", "Ready") if @live %></div>
  <div id="echo-cond"><%= @live ? echo { "<script>x</script>" } : "" %></div>
  <div id="label-cond"><%= @live ? label_from({ label: "<script>y</script>" }) : "" %></div>
  <div id="msg-wrap"><%= message_tag("1") do %><b>hi</b><% end %></div>
  <%= link_to "Back", settings_tags_path(@back) %>
  <span id="bare-path"><%= settings_tags_path(@back) %></span>
  <span id="opt-seg"><%= top_path(@length) %></span>
  <span id="opt-anchor"><%= top_path(anchor: "list") %></span>
  <%= form_with url: settings_tags_path(back_params), method: :get do %>
    <button type="submit">Go</button>
  <% end %>
  <%= form_with url: properties_settings_tag_path(@entry_name, @back), method: :patch do %>
    <button type="submit">Save</button>
  <% end %>
</div>
"#,
        )
        .write(
            "app/controllers/workstreams_controller.rb",
            r#"class WorkstreamsController < ApplicationController
  def show
    load_show
    render :show
  end

  private

  def load_show
    @tag = Tag.normalize(params[:tag])
    @tags = Tag.order(:id).to_a
  end
end
"#,
        )
        .write(
            "app/views/workstreams/show.html.erb",
            r#"<nav>
  <%= link_to "Cards", workstream_path(@tag) %>
  <%= link_to "Epics", workstream_path(@tag, aba: "epicos") %>
  <% @tags.each do |tag| %>
    <%= link_to tag.name, tag_path(tag) %>
  <% end %>
</nav>
"#,
        )
        .run_ruby(
            r#"
require "stringio"

# 1–3: inputs, unescaped conditional badges, trailing query-options Hash
res1 = Main.run_rack({
  "REQUEST_METHOD" => "GET", "PATH_INFO" => "/demo_inputs", "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000", "rack.url_scheme" => "http", "rack.input" => StringIO.new("")
})
body1 = +""
res1[2].each { |c| body1 << c.to_s }
raise "status=#{res1[0]} body=#{body1}" unless res1[0] == 200
raise "missing number input: #{body1}" unless body1.include?('<input type="number" name="days" id="days" value="7" min="1" max="30" step="1" />')
raise "missing search input: #{body1}" unless body1.include?('<input type="search" name="q" id="q" value="abc" placeholder="Search" />')
raise "missing date input: #{body1}" unless body1.include?('<input type="date" name="since" id="since" value="2026-01-01" />')
raise "missing file input: #{body1}" unless body1.include?('<input type="file" name="avatar" id="avatar" accept="image/png" />')
raise "escaped badge leak: #{body1}" if body1.include?("&lt;span")
raise "missing offline badge: #{body1}" unless body1.include?('<div id="badge"><span class="badge is-none"><span class="dot"></span><span>Offline</span></span></div>')
raise "rescued block helper escaped: #{body1}" unless body1.include?('<div id="msg-wrap"><div id="msg_1"><b>hi</b></div></div>')
raise "missing back link query: #{body1}" unless body1.include?('href="/settings_tags?q=rust"')
raise "missing bare path query: #{body1}" unless body1.include?('<span id="bare-path">/settings_tags?q=rust</span>')
raise "missing optional seg path: #{body1}" unless body1.include?('<span id="opt-seg">/top/7</span>')
raise "optional route anchor broken: #{body1}" unless body1.include?('<span id="opt-anchor">/top#list</span>')
raise "missing form back_params query: #{body1}" unless body1.include?('action="/settings_tags?q=ruby"')
raise "missing properties form query: #{body1}" unless body1.include?('action="/settings_tags/roundhouse/properties?q=rust"')

res2 = Main.run_rack({
  "REQUEST_METHOD" => "GET", "PATH_INFO" => "/demo_inputs", "QUERY_STRING" => "live=1",
  "HTTP_HOST" => "127.0.0.1:3000", "rack.url_scheme" => "http", "rack.input" => StringIO.new("")
})
body2 = +""
res2[2].each { |c| body2 << c.to_s }
raise "missing live badge: #{body2}" unless body2.include?('<div id="badge"><span class="badge is-online"><span class="dot"></span><span>Live</span></span></div>')
raise "missing opt badge: #{body2}" unless body2.include?('<div id="opt-badge"><span class="badge is-ok"><span class="dot"></span><span>Ready</span></span></div>')
raise "unproven block conditional not escaped: #{body2}" unless body2.include?('<div id="echo-cond">&lt;script&gt;x&lt;/script&gt;</div>')
raise "unclassified helper conditional not escaped: #{body2}" unless body2.include?('<div id="label-cond">&lt;script&gt;y&lt;/script&gt;</div>')

# 4: @tag String ivar not projected to .id despite model Tag existing,
# while a block param `|tag|` shadowing `@tag` still projects its Tag record.
t_row = Tag.create!(name: "active")
res3 = Main.run_rack({
  "REQUEST_METHOD" => "GET", "PATH_INFO" => "/workstreams/RoundHouse", "QUERY_STRING" => "",
  "HTTP_HOST" => "127.0.0.1:3000", "rack.url_scheme" => "http", "rack.input" => StringIO.new("")
})
body3 = +""
res3[2].each { |c| body3 << c.to_s }
raise "workstream status=#{res3[0]} body=#{body3}" unless res3[0] == 200
raise "missing workstream link: #{body3}" unless body3.include?('href="/workstreams/roundhouse"')
raise "missing workstream epics link: #{body3}" unless body3.include?('href="/workstreams/roundhouse?aba=epicos"')
raise "shadowed block param tag_path broken: #{body3}" unless body3.include?(%(href="/tags/#{t_row.id}"))

# 5: dynamic rel.joins(:cards) / rel.left_joins(:cards)
b1 = Board.create!(name: "With Card")
b2 = Board.create!(name: "Empty")
Card.create!(board: b1, title: "Hello")
joined = DemosController.boards_with_cards_for(Board.all)
raise "joins(:cards) got #{joined.map(&:name).inspect}" unless joined.map(&:name) == ["With Card"]
left = DemosController.boards_left_joined(Board.all)
raise "left_joins(:cards) got #{left.map(&:name).inspect}" unless left.map(&:name) == ["With Card", "Empty"]
dedup = DemosController.boards_joins_then_left_joins(Board.all)
raise "joins+left_joins dedup got #{dedup.map(&:name).inspect}" unless dedup.map(&:name) == ["With Card"]
left_through = DemosController.boards_left_joined_tags(Board.all)
raise "left_joins(:tags) through dropped empty boards: #{left_through.map(&:name).inspect}" unless left_through.map(&:name) == ["With Card", "Empty"]
Note.create!(notable_id: b2.id, notable_type: "Card", body: "wrong type")
Note.create!(notable_id: b1.id, notable_type: "Board", body: "right type")
poly = DemosController.boards_joined_notes(Board.all)
raise "polymorphic joins(:notes) leaked wrong type: #{poly.map(&:name).inspect}" unless poly.map(&:name) == ["With Card"]
ScopedItem.create!(board: b1, active: true)
ScopedItem.create!(board: b2, active: false)
Current.only_active = false
all_scoped = DemosController.boards_joined_scoped_items(Board.all)
raise "runtime default_scope off got #{all_scoped.map(&:name).inspect}" unless all_scoped.map(&:name) == ["With Card", "Empty"]
Current.only_active = true
only_active_scoped = DemosController.boards_joined_scoped_items(Board.all)
raise "runtime default_scope on got #{only_active_scoped.map(&:name).inspect}" unless only_active_scoped.map(&:name) == ["With Card"]
Current.reset
begin
  Board.all.joins(:nonexistent)
  raise "unknown join did not raise"
rescue RuntimeError => e
  raise "unexpected error: #{e.message}" unless e.message.include?("nonexistent")
end
begin
  Board.all.joins(:active_tags)
  raise "scoped through join did not raise"
rescue RuntimeError => e
  raise "unexpected scoped through error: #{e.message}" unless e.message.include?("active_tags")
end
begin
  Board.all.joins(:featured_tag)
  raise "has_one through join did not raise"
rescue RuntimeError => e
  raise "unexpected has_one through error: #{e.message}" unless e.message.include?("featured_tag")
end

puts "ALL OK"
"#,
        )
        .assert_passes();
}
