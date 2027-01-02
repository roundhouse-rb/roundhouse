//! Multi-model Pagy 43 fixture (union of `ActiveRecord::Relation` across models and `Array`).
//! Shared by `emit_and_run::pagy` (ruby) and `spinel_toolchain::pagy_multi_model`.

use super::emit_and_run;

/// Real-blog overlaid with Pagy 43.8.8, keeping `@articles = Article.none`
/// for `index.json.jbuilder` while rendering neutral `@records` via shared
/// `body` in `articles/index.html.erb`.
pub fn app_with_index(index_body: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "Gemfile.lock",
            "    debug (1.11.1)\n",
            "    pagy (43.8.8)\n      json\n      yaml\n    debug (1.11.1)\n",
        )
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  pagy (~> 43.0)\n")
        .edit(
            "app/controllers/articles_controller.rb",
            "@articles = Article.includes(:comments).order(created_at: :desc)",
            &format!("@articles = Article.none\n    {index_body}"),
        )
        .edit(
            "app/views/articles/index.html.erb",
            "  <div id=\"articles\" class=\"min-w-full divide-y divide-gray-200 space-y-5\">\n    <% if @articles.any? %>\n      <%= render @articles %>\n    <% else %>\n      <p class=\"text-center my-10\">No articles found.</p>\n    <% end %>\n  </div>\n</div>",
            "  <div id=\"records\"><%= @records.map(&:body).join(\"|\") %></div>\n  <% if @pagy.last > 1 %>\n    <div id=\"nav\"><%== @pagy.series_nav %></div>\n  <% end %>\n  <div id=\"info\"><%== @pagy.info_tag %></div>\n  <div id=\"meta\"><%= @pagy.count %>|<%= @pagy.page %>|<%= @pagy.pages %>|<%= @pagy.last %></div>\n</div>",
        )
}

/// Multi-model Pagy 43 app shared by `emit_and_run::pagy::multi_model_paginator_on_native_ruby`
/// and `spinel_toolchain::pagy_multi_model::multi_model_paginator_on_spinel`:
/// - `ArticlesController#index`: `:offset` over `Relation(Article) | Relation(Comment) | Array[Article]`
/// - `ArticlesController#feed`: `:countless` over `Relation(Article) | Relation(Comment)`
/// Both actions assign neutral `@records` and render shared `body`.
pub fn app() -> emit_and_run::Overlay {
    app_with_index(
        "scope = if params[:kind] == \"comments\"\n      Comment.order(:id)\n    elsif params[:kind] == \"array\"\n      Article.order(:id).to_a\n    else\n      Article.order(:id)\n    end\n    @pagy, @records = pagy(scope, limit: 2)",
    )
    .edit(
        "config/routes.rb",
        "  root \"articles#index\"\n",
        "  root \"articles#index\"\n  get \"/feed\", to: \"articles#feed\"\n",
    )
    .edit(
        "app/controllers/articles_controller.rb",
        "  # GET /articles/1 or /articles/1.json\n",
        "  def feed\n    scope = params[:kind] == \"comments\" ? Comment.order(:id) : Article.order(:id)\n    @pagy, @records = pagy(:countless, scope, limit: 2)\n  end\n\n  # GET /articles/1 or /articles/1.json\n",
    )
    .write(
        "app/views/articles/feed.html.erb",
        "<div id=\"records\"><%= @records.map(&:body).join(\"|\") %></div>\n<% if @pagy.last > 1 %>\n  <div id=\"nav\"><%== @pagy.series_nav %></div>\n<% end %>\n<div id=\"info\"><%== @pagy.info_tag %></div>\n<div id=\"meta\"><%= @pagy.page %>|<%= @pagy.last %></div>\n",
    )
}

pub const ASSERTIONS: &str = r##"
Comment.delete_all
Article.delete_all
a1 = Article.create!(title: "A1", body: "article body one")
Article.create!(title: "A2", body: "article body two")
Article.create!(title: "A3", body: "article body three")
3.times { |i| Comment.create!(article_id: a1.id, commenter: "c#{i + 1}", body: "comment body #{i + 1}") }

def run_action(action, path, kind, query)
  controller = ArticlesController.new
  controller.request_method = "GET"
  controller.request_path = path
  controller.query_string = query
  controller.params = { "kind" => kind }
  controller.process_action(action)
  controller.body
end

idx_art_1 = run_action(:index, "/articles", "articles", "kind=articles")
raise "index articles p1: #{idx_art_1}" unless idx_art_1.include?(%(<div id="records">article body one|article body two</div>)) && idx_art_1.include?(%(<div id="meta">3|1|2|2</div>))

idx_art_2 = run_action(:index, "/articles", "articles", "kind=articles&page=2")
raise "index articles p2: #{idx_art_2}" unless idx_art_2.include?(%(<div id="records">article body three</div>)) && idx_art_2.include?(%(<div id="meta">3|2|2|2</div>))

idx_cmt_1 = run_action(:index, "/articles", "comments", "kind=comments")
raise "index comments p1: #{idx_cmt_1}" unless idx_cmt_1.include?(%(<div id="records">comment body 1|comment body 2</div>)) && idx_cmt_1.include?(%(<div id="meta">3|1|2|2</div>))

idx_arr_2 = run_action(:index, "/articles", "array", "kind=array&page=2")
raise "index array p2: #{idx_arr_2}" unless idx_arr_2.include?(%(<div id="records">article body three</div>)) && idx_arr_2.include?(%(<div id="meta">3|2|2|2</div>))

feed_art_1 = run_action(:feed, "/feed", "articles", "kind=articles")
raise "feed articles p1: #{feed_art_1}" unless feed_art_1.include?(%(<div id="records">article body one|article body two</div>)) && feed_art_1.include?("page=2+2") && feed_art_1.include?("Page 1 of 2")

feed_cmt_2 = run_action(:feed, "/feed", "comments", "kind=comments&page=2+2")
raise "feed comments p2: #{feed_cmt_2}" unless feed_cmt_2.include?(%(<div id="records">comment body 3</div>)) && feed_cmt_2.include?(%(<div id="meta">2|2</div>))

puts "pagy43 multi-model spinel passed"
"##;
