//! Block parameters of collection iterators in `apply_route_param_lowering`:
//!
//! When an app has a `Tag` model and a view iterates over a string list
//! (`card.tag_list.each do |tag| ... board_path(board, tag: tag) ... end`),
//! Signal (3)'s bare-name heuristic used to assume `tag` was a `Tag` model
//! record and rewrite it to `tag.id` / `tag.id.to_s`, raising
//! `NoMethodError: undefined method 'id' for an instance of String`.
//!
//! Lexically scoping iterator block parameters keeps non-model iterators
//! (`card.tag_list`, `["a", "b"]`, `pluck(:name)`) from triggering the
//! bare-name heuristic while preserving projection for model collections
//! (`board.tags.each do |tag|`, `Tag.all.each do |item|`) and outer bindings.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn iterator_block_param_scoping_preserves_scalar_and_model_route_args() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "boards", force: :cascade do |t|
    t.string "slug", null: false
  end

  create_table "cards", force: :cascade do |t|
    t.bigint "board_id", null: false
    t.string "tags"
  end

  create_table "tags", force: :cascade do |t|
    t.bigint "board_id", null: false
    t.string "name", null: false
  end

  create_table "topics", force: :cascade do |t|
    t.bigint "board_id", null: false
    t.string "slug", null: false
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
  has_many :cards
  has_many :tags
  has_many :topics

  def to_param
    slug
  end
end
"#,
        )
        .write(
            "app/models/card.rb",
            r#"class Card < ApplicationRecord
  belongs_to :board

  def tag_list
    raw = tags.to_s
    return @tag_list if @tag_list_key == raw
    @tag_list_key = raw
    @tag_list = raw.split(",").map(&:strip).reject(&:empty?)
  end
end
"#,
        )
        .write(
            "app/models/tag.rb",
            r#"class Tag < ApplicationRecord
  belongs_to :board
end
"#,
        )
        .write(
            "app/models/topic.rb",
            r#"class Topic < ApplicationRecord
  belongs_to :board

  def to_param
    slug
  end
end
"#,
        )
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write(
            "app/controllers/boards_controller.rb",
            r#"class BoardsController < ApplicationController
  def show
    @board = Board.find_by!(slug: params[:slug])
    @card = @board.cards.first
    @tag = @board.tags.first
  end
end
"#,
        )
        .write(
            "app/views/boards/show.html.erb",
            r###"<% @card.tag_list.each do |tag| %>
  <%= link_to "##{tag}", board_path(@board, tag: tag) %>
  <%= link_to "rm #{tag}", board_card_tag_path(@board, @card, tag) %>
<% end %>
<% @board.tags.each do |tag| %>
  <%= link_to tag.name, tag_path(tag) %>
<% end %>
<% @board.topics.each do |topic| %>
  <%= link_to topic.slug, topic_path(topic) %>
<% end %>
<% Topic.all.each do |item| %>
  <%= link_to item.slug, topic_path(item) %>
<% end %>
<%= link_to "outer", tag_path(@tag) %>
"###,
        )
        .write(
            "config/routes.rb",
            r#"Rails.application.routes.draw do
  resources :boards, param: :slug, only: %i[show] do
    resources :cards, only: [] do
      resources :tags, only: %i[show], param: :name
    end
  end
  resources :tags, only: %i[show]
  resources :topics, only: %i[show]
end
"#,
        )
        .run_ruby(
            r##"
board = Board.create!(slug: "engenharia")
Card.create!(board: board, tags: "roundhouse,ruby")
tag_rec = Tag.create!(board: board, name: "backend")
Topic.create!(board: board, slug: "compilers")

status, _headers, body = Main.run_rack(
  "REQUEST_METHOD" => "GET",
  "PATH_INFO" => "/boards/engenharia",
  "QUERY_STRING" => "",
  "HTTP_ACCEPT" => "text/html",
  "rack.input" => StringIO.new("")
)
html = +""
body.each { |part| html << part }
raise "status=#{status} html=#{html}" unless status == 200
raise "missing query tag link: #{html}" unless html.include?('href="/boards/engenharia?tag=roundhouse"')
raise "missing second query tag link: #{html}" unless html.include?('href="/boards/engenharia?tag=ruby"')
raise "missing positional string tag link: #{html}" unless html.include?('href="/boards/engenharia/cards/1/tags/roundhouse"')
raise "expected 2 /tags/#{tag_rec.id} links (board.tags + outer @tag): #{html}" unless html.scan("href=\"/tags/#{tag_rec.id}\"").length == 2
raise "expected 2 /topics/compilers links (board.topics + Topic.all): #{html}" unless html.scan('href="/topics/compilers"').length == 2
puts "ALL OK"
"##,
        )
        .assert_passes();
}
