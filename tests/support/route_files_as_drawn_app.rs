//! Route files written by hand whose table Rails 8.1.4 draws in a way of its own (#2438): shallow member routes, a dotted
//! path beside the bare one, an extension no format is registered for, and path text a URL does not hold. Each answer is
//! what `bin/rails routes` and a request gave there.

use super::emit_and_run;

const ROUTES: &str = r#"Rails.application.routes.draw do
  resources :shelves, shallow: true, only: :index do
    get :peek, on: :member, to: "pages#show"
    get :all, on: :collection, to: "pages#show"
    resources :posts, only: [:index, :show] do
      member { get :preview, to: "pages#show" }
      member { scope(path: "extra") { get :trial, to: "pages#show" } }
      resource :cover, only: :show do
        get :big, on: :member, to: "pages#show"
      end
      resources :notes, shallow: false, only: [:index, :show]
    end
    namespace :back do
      resources :tags, only: [:index, :show]
    end
  end
  scope "shop", as: "shop" do
    resources :racks, only: [] do
      resources :bins, shallow: true, only: [:index, :edit]
    end
  end
  shallow do
    resources :rooms, only: [] do
      resources :desks, only: :show
    end
  end

  get "feed.json", to: "pages#show"
  get "feed.xml", to: "pages#seen"
  get "feed", to: "pages#seen"
  get :first, to: "pages#seen"
  get "num/:id", to: "pages#seen", constraints: { id: /\d+/ }
  get "fixed", to: "pages#seen", format: false

  get "help desk/status", to: "pages#show"
  get "docs//status", to: "pages#seen"
  get "café/", to: "pages#seen"
  get "pct%20x", to: "pages#seen"

  # The blog's views link to these.
  resources(:articles) { resources :comments, only: [:create, :destroy] }
end
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("config/routes.rb", ROUTES)
        .write(
            "app/controllers/pages_controller.rb",
            "class PagesController < ApplicationController\n  def show\n    render plain: \"show\"\n  end\n\n  def seen\n    render plain: \"seen\"\n  end\nend\n",
        )
}

pub const SCRIPT: &str = r##"
table = Main.route_table
asked = lambda do |path|
  found = ActionDispatch::Router.match("GET", path, table)
  found.nil? ? "404" : "#{found.action} #{found.path_params.map { |k, v| "#{k}=#{v}" }.sort.join(",")}".strip
end
want = {
  "/shelves/1/peek" => "show id=1", "/shelves/all" => "show", "/shelves/1/posts" => "index shelf_id=1",
  "/posts/7" => "show id=7", "/shelves/1/posts/7" => "404",
  "/posts/7/preview" => "show id=7", "/shelves/1/posts/7/preview" => "404",
  "/posts/7/extra/trial" => "show id=7", "/extra/posts/7/extra/trial" => "404",
  "/posts/7/cover" => "show post_id=7", "/posts/7/cover/big" => "show post_id=7",
  "/posts/7/notes" => "index post_id=7", "/posts/7/notes/3" => "show id=3,post_id=7", "/notes/3" => "404",
  "/shelves/1/back/tags" => "index shelf_id=1", "/back/tags/2" => "show id=2", "/shelves/1/back/tags/2" => "404",
  "/shop/racks/1/bins" => "index rack_id=1", "/shop/bins/2/edit" => "edit id=2", "/desks/4" => "show id=4",
  "/feed.json" => "show", "/feed.xml" => "seen", "/feed.csv" => "seen format=csv", "/feed" => "seen", "/feed.json.xml" => "show format=xml",
  "/first.xlsx" => "seen format=xlsx", "/first.a-b" => "seen format=a-b", "/first.foo.bar" => "404", "/first." => "404",
  "/num/7.docx" => "seen format=docx,id=7", "/num/x.docx" => "404", "/fixed.docx" => "404",
  "/help%20desk/status" => "show", "/docs/status" => "seen", "/docs//status" => "seen", "//docs///status/" => "seen",
  "/caf%C3%A9" => "seen", "/pct%2520x" => "seen", "/pct%20x" => "404",
}
apart = want.map { |path, answer| [path, answer, asked.call(path)] }.reject { |_, answer, got| answer == got }
raise apart.map { |path, answer, got| "#{path}: #{got}, want #{answer}" }.join("\n") unless apart.empty?
helpers = [
  RouteHelpers.preview_post_path(7), RouteHelpers.post_path(7), RouteHelpers.shelf_posts_path(1), RouteHelpers.post_note_path(7, 3),
  RouteHelpers.big_post_cover_path(7), RouteHelpers.back_tag_path(2), RouteHelpers.shelf_back_tags_path(1),
  RouteHelpers.edit_shop_bin_path(2), RouteHelpers.shop_rack_bins_path(1), RouteHelpers.docs_status_path,
]
raise helpers.inspect unless helpers == [
  "/posts/7/preview", "/posts/7", "/shelves/1/posts", "/posts/7/notes/3", "/posts/7/cover/big", "/back/tags/2", "/shelves/1/back/tags",
  "/shop/bins/2/edit", "/shop/racks/1/bins", "/docs/status",
]
puts "routes as drawn passed"
"##;
