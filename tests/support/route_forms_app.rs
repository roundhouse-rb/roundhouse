//! Route forms Action Pack's own routing tests draw, and the constraints it asks of a request. The expected lines are
//! ActionDispatch 8.1.4's.

use super::emit_and_run;

pub const DRAWN: &str = r##"/notes/summary-text 200 notes#summary_text
/notes/new/preview 200 notes#preview
/notes/new/draft 200 notes#draft
/notes/4/own 200 notes#custom 4
/notes/4 200 notes#show 4
/tags 200 tags#index
/labels 200 labels#index
/lists/ab 200 lists#show ab
/lists/12 404
/lists/ab/items/3 200 items#show 3 ab
/lists/12/items/3 404
/lists/ab/items/x 404
/login 200 sessions#fresh
/logout 200 sessions#gone
/search 200 search#search
/pages 200 pages#show home
/pages/7 200 pages#show 7
/clubs 200 clubs#index
/clubs/1 404
/teams 404
/teams/1 200 teams#show 1
/plans/neu 200 plans#new
/plans/new 404
/plans/2/aendern 200 plans#edit 2
/plans/2/an 200 plans#activate 2
/plans/2/activate 404
/v3/admin/me 200 mes#show
/shelves 200 shelves#front
/sections/1/edit 200 sections#edit 1
/sections/1/2 200 sections#show 1/2
/hooks/abc 200 hooks#show
/hooks/123 404
"##;

pub const DRAWN_SCRIPT: &str = r##"PATHS = %w[/notes/summary-text /notes/new/preview /notes/new/draft /notes/4/own /notes/4 /tags /labels /lists/ab /lists/12 /lists/ab/items/3 /lists/12/items/3 /lists/ab/items/x /login /logout /search /pages /pages/7 /clubs /clubs/1 /teams /teams/1 /plans/neu /plans/new /plans/2/aendern /plans/2/an /plans/2/activate /v3/admin/me /shelves /sections/1/edit /sections/1/2 /hooks/abc /hooks/123]

PATHS.each do |path|
  at, query = path.split("?")
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => at.to_s, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "SERVER_NAME" => "x", "SERVER_PORT" => "80",
          "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html" }
  status, body = Main.dispatch_core(env, StringIO.new(""))
  puts "#{path} #{status} #{body if status == 200}".rstrip
end
"##;

pub const ASKED: &str = r##"/as/index 404
/bs/index 200 b index
/c 404
/ds 404
/es 404
/fs/index 404
/gs/index 404
/hs 404
/ 404
/?admin=1 200 b index
/x1 404
/x2 200 a index
/x3 404
/x4 404
/x4?a=1 200 a index
/x5 200 a index
/x5?a=1 404
/x6 200 a index
/x7 404
/ip/10.0.0.1 200 a show
/ip/abc 404
/page/abc 200 a show
/page/123 404
/home/in 200 a show
/123/in 404
"##;

pub const ASKED_SCRIPT: &str = r##"PATHS = %w[/as/index /bs/index /c /ds /es /fs/index /gs/index /hs / /?admin=1 /x1 /x2 /x3 /x4 /x4?a=1 /x5 /x5?a=1 /x6 /x7 /ip/10.0.0.1 /ip/abc /page/abc /page/123 /home/in /123/in]

PATHS.each do |path|
  at, query = path.split("?")
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => at.to_s, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "SERVER_NAME" => "x", "SERVER_PORT" => "80",
          "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html" }
  status, body = Main.dispatch_core(env, StringIO.new(""))
  puts "#{path} #{status} #{body if status == 200}".rstrip
end
"##;

/// A requirement written in more than one place.
pub const ORDERED: &str = r##"/cr1/1/bs/12 200 b show 12
/cr1/1/bs/ab 404
/ns/12/admin/live 200 a show 12
/ns/ab/admin/live 404
/ns/12/in/live 200 a show 12
/ns/ab/in/live 404
/conc/12/ping 200 a show 12
/conc/ab/ping 404
/rt/12 200 a show 12
/rt/ab 404
/n1/12/live 200 a show 12
/n1/ab/live 404
/n2/12/live 200 a show 12
/n2/ab/live 404
/n3/12/live 404
/n3/ab/live 200 a show ab
/n4/12/live 404
/n4/ab/live 200 a show ab
/n7/12/live 404
/n7/ab/live 200 a show ab
/n7/12/two 404
/n7/ab/two 200 a show ab
/n7/12/three 404
/n7/ab/three 200 a show ab
/n7/12/four 404
/n7/ab/four 200 a show ab
/n7/12/five 404
/n7/ab/five 200 a show ab
/m1/12/live 404
/m1/ab/live 200 a show ab
/m2/12/live 404
/m2/ab/live 200 a show ab
/v1/12 404
/v1/ab 200 a show ab
/v2/12 404
/v2/ab 200 a show ab
/v3/12 200 a show 12
/v3/ab 404
/res/1/cs/12 200 c show 12
/res/1/cs/ab 404
/res/1/cs/12/ping 404
/res/1/cs/ab/ping 404
/res/1/cs/12/pong 200 a show 12
/res/1/cs/ab/pong 404
"##;

pub const ORDERED_SCRIPT: &str = r##"P = %w[cr1/1/bs/X ns/X/admin/live ns/X/in/live conc/X/ping rt/X n1/X/live n2/X/live n3/X/live n4/X/live n7/X/live n7/X/two n7/X/three n7/X/four n7/X/five m1/X/live m2/X/live v1/X v2/X v3/X res/1/cs/X res/1/cs/X/ping res/1/cs/X/pong]
PATHS = P.flat_map { |q| %w[12 ab].map { |v| "/" + q.sub("X", v) } }

PATHS.each do |path|
  at, query = path.split("?")
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => at.to_s, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "SERVER_NAME" => "x", "SERVER_PORT" => "80",
          "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html" }
  status, body = Main.dispatch_core(env, StringIO.new(""))
  puts "#{path} #{status} #{body if status == 200}".rstrip
end
"##;

/// The forms beside those: what is written as a path and what as an action, and a requirement for a segment and for the request.
pub const BESIDE: &str = r##"/files/12 200 b#show   12
/files/abc 404
/bs/abc 200 b#show abc
/bs/12 404
/cs/abc 200 c#show abc
/cs/12 404
/ds/1/sample 200 d#sample 1
/ds/1/preview 404
/ds/1/custom 200 d#custom 1
/ds/1/edit 200 d#custom 1
/ds/1/aendern 404
/es/1/preview 200 e#sample 1
/es/1/sample 404
/fs/new 200 f#show
/fs/new/show 404
/gs 200 g#index
/gs/3 200 g#show 3
/hs 200 h#index
/hs/1 200 h#show 1
/ 200 b#index
/r/abc 200 b#index
/r/12 404
/ua1 404
/ua2 200 a#custom
/live 404
/zz/live 404
/sections/neu 200 a#new
/sections/new 404
"##;

pub const BESIDE_SCRIPT: &str = r##"PATHS = %w[/files/12 /files/abc /bs/abc /bs/12 /cs/abc /cs/12 /ds/1/sample /ds/1/preview /ds/1/custom /ds/1/edit /ds/1/aendern /es/1/preview /es/1/sample /fs/new /fs/new/show /gs /gs/3 /hs /hs/1 / /r/abc /r/12 /ua1 /ua2 /live /zz/live /sections/neu /sections/new]

PATHS.each do |path|
  at, query = path.split("?")
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => at.to_s, "QUERY_STRING" => query.to_s, "HTTP_HOST" => "x", "SERVER_NAME" => "x", "SERVER_PORT" => "80",
          "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html" }
  status, body = Main.dispatch_core(env, StringIO.new(""))
  puts "#{path} #{status} #{body if status == 200}".rstrip
end
"##;

pub fn drawn_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/clubs_controller.rb", r##"class ClubsController < ActionController::Base
  def index
    render plain: "clubs#index #{params[:id]} #{params[:list_id]}"
  end

  def show
    render plain: "clubs#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/hooks_controller.rb", r##"class HooksController < ActionController::Base
  def show
    render plain: "hooks#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/items_controller.rb", r##"class ItemsController < ActionController::Base
  def show
    render plain: "items#show #{params[:id]} #{params[:list_id]}"
  end

  def index
    render plain: "items#index #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/labels_controller.rb", r##"class LabelsController < ActionController::Base
  def index
    render plain: "labels#index #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/lists_controller.rb", r##"class ListsController < ActionController::Base
  def show
    render plain: "lists#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/mes_controller.rb", r##"class MesController < ActionController::Base
  def show
    render plain: "mes#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/notes_controller.rb", r##"class NotesController < ActionController::Base
  def index
    render plain: "notes#index #{params[:id]} #{params[:list_id]}"
  end

  def show
    render plain: "notes#show #{params[:id]} #{params[:list_id]}"
  end

  def edit
    render plain: "notes#edit #{params[:id]} #{params[:list_id]}"
  end

  def new
    render plain: "notes#new #{params[:id]} #{params[:list_id]}"
  end

  def preview
    render plain: "notes#preview #{params[:id]} #{params[:list_id]}"
  end

  def draft
    render plain: "notes#draft #{params[:id]} #{params[:list_id]}"
  end

  def summary_text
    render plain: "notes#summary_text #{params[:id]} #{params[:list_id]}"
  end

  def custom
    render plain: "notes#custom #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/pages_controller.rb", r##"class PagesController < ActionController::Base
  def show
    render plain: "pages#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/plans_controller.rb", r##"class PlansController < ActionController::Base
  def index
    render plain: "plans#index #{params[:id]} #{params[:list_id]}"
  end

  def new
    render plain: "plans#new #{params[:id]} #{params[:list_id]}"
  end

  def edit
    render plain: "plans#edit #{params[:id]} #{params[:list_id]}"
  end

  def activate
    render plain: "plans#activate #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/search_controller.rb", r##"class SearchController < ActionController::Base
  def search
    render plain: "search#search #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/sections_controller.rb", r##"class SectionsController < ActionController::Base
  def show
    render plain: "sections#show #{params[:id]} #{params[:list_id]}"
  end

  def edit
    render plain: "sections#edit #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/sessions_controller.rb", r##"class SessionsController < ActionController::Base
  def fresh
    render plain: "sessions#fresh #{params[:id]} #{params[:list_id]}"
  end

  def gone
    render plain: "sessions#gone #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/shelves_controller.rb", r##"class ShelvesController < ActionController::Base
  def index
    render plain: "shelves#index #{params[:id]} #{params[:list_id]}"
  end

  def front
    render plain: "shelves#front #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/tags_controller.rb", r##"class TagsController < ActionController::Base
  def index
    render plain: "tags#index #{params[:id]} #{params[:list_id]}"
  end

  def show
    render plain: "tags#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("app/controllers/teams_controller.rb", r##"class TeamsController < ActionController::Base
  def index
    render plain: "teams#index #{params[:id]} #{params[:list_id]}"
  end

  def show
    render plain: "teams#show #{params[:id]} #{params[:list_id]}"
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  resources :notes do
    get "summary-text", on: :collection
    new do
      get :preview
    end
    get :draft, on: :new
    get "own" => :custom, on: :member
  end
  resources :tags, :labels, only: :index
  resources :lists, id: /[a-z]+/, only: :show do
    resources :items, id: /\d+/, only: [:show, :index]
  end
  controller :sessions do
    get "login" => :fresh
    get "logout" => :gone
  end
  get "search" => "search"
  defaults id: "home" do
    get "pages/(:id)", to: "pages#show"
  end
  scope only: :index do
    resources :clubs
    resources :teams, only: :show
  end
  resources_path_names new: "neu"
  resources :plans, path_names: { edit: "aendern", activate: "an" }, only: [:index, :new, :edit] do
    get :activate, on: :member
  end
  scope :v3, :admin do
    resource :me, only: :show
  end
  resources :shelves, only: :index do
    root to: "shelves#front"
  end
  resources :sections, id: /.+/, only: [:show, :edit]
  get "/hooks/*path", to: "hooks#show", constraints: { path: /[a-z]+/ }
end
"##)
}

pub fn asked_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/as_controller.rb", r##"class AsController < ActionController::Base
  def index
    render plain: "a index"
  end

  def show
    render plain: "a show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/bs_controller.rb", r##"class BsController < ActionController::Base
  def index
    render plain: "b index"
  end

  def show
    render plain: "b show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/cs_controller.rb", r##"class CsController < ActionController::Base
  def index
    render plain: "c index"
  end

  def show
    render plain: "c show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/ds_controller.rb", r##"class DsController < ActionController::Base
  def index
    render plain: "d index"
  end

  def show
    render plain: "d show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/es_controller.rb", r##"class EsController < ActionController::Base
  def index
    render plain: "e index"
  end

  def show
    render plain: "e show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/fs_controller.rb", r##"class FsController < ActionController::Base
  def index
    render plain: "f index"
  end

  def show
    render plain: "f show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/gs_controller.rb", r##"class GsController < ActionController::Base
  def index
    render plain: "g index"
  end

  def show
    render plain: "g show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/hs_controller.rb", r##"class HsController < ActionController::Base
  def index
    render plain: "h index"
  end

  def show
    render plain: "h show #{params[:id]}"
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  get "/as/index", to: "as#index", constraints: { ip: /192\.168\.1\.\d{1,3}/ }
  get "/bs/index", to: "bs#index", constraints: { ip: /1\.1\.1\.1/ }
  resource :c, controller: "cs", only: :show, constraints: { ip: /192\.168\.1\.\d{1,3}/ }
  resources :ds, only: :index, constraints: { ip: /192\.168\.1\.\d{1,3}/ }
  resources :es, only: :index, constraints: { subdomain: "api" }
  constraints(ip: /192\.168\.1\.\d{1,3}/) { get "/fs/index", to: "fs#index" }
  scope constraints: { ip: /192\.168\.1\.\d{1,3}/ } do
    get "/gs/index", to: "gs#index"
    resources :hs, only: :index
  end
  get "/x1", to: "as#index", constraints: { user_agent: /Fox/ }
  get "/x2", to: "as#index", constraints: { request_method: ["GET", "PUT"] }
  get "/x3", to: "as#index", constraints: { request_method: ["POST"] }
  get "/x4", to: "as#index", constraints: { query_string: true }
  get "/x5", to: "as#index", constraints: { query_string: false }
  get "/x6", to: "as#index", constraints: { port: 80 }
  get "/x7", to: "as#index", constraints: { port: /81/ }
  get "/ip/:ip", to: "as#show", constraints: { ip: /[0-9.]+/ }
  get "/page/*path", to: "as#show", constraints: { path: /[a-z]+/ }
  scope ":host" do
    get "in", to: "as#show", constraints: { host: /[a-z]+/ }
  end
  namespace :adm, constraints: { ip: /192\.168/ } do
    get "x", to: "/as#index"
  end
  root to: "bs#index", constraints: ->(r) { r.params["admin"] == "1" }, as: :first_root
  root to: "as#index", constraints: { ip: /192\.168\.1\.\d{1,3}/ }
end
"##)
}

pub fn ordered_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/as_controller.rb", r##"class AsController < ActionController::Base
  def index
    render plain: "a index"
  end

  def show
    render plain: "a show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/bs_controller.rb", r##"class BsController < ActionController::Base
  def index
    render plain: "b index"
  end

  def show
    render plain: "b show #{params[:id]}"
  end
end
"##)
        .write("app/controllers/cs_controller.rb", r##"class CsController < ActionController::Base
  def index
    render plain: "c index"
  end

  def show
    render plain: "c show #{params[:id]}"
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  concern :pingable do
    get "ping", to: "as#show"
  end
  scope "cr1/:id", constraints: { id: /\d+/ } do
    resources :bs, only: :show
  end
  scope "ns/:id", constraints: { id: /\d+/ } do
    namespace :admin do
      get "live", to: "/as#show"
    end
    scope module: nil, path: "in" do
      get "live", to: "as#show"
    end
  end
  scope "conc/:id", constraints: { id: /\d+/ } do
    concerns :pingable
  end
  scope "rt/:id", constraints: { id: /\d+/ } do
    root to: "as#show", as: :rt_root
  end
  scope "n1/:id", id: /\d+/ do
    scope constraints: { id: /[a-z]+/ } do
      get "live", to: "as#show"
    end
  end
  scope "n2/:id", id: /\d+/ do
    constraints(id: /[a-z]+/) { get "live", to: "as#show" }
  end
  scope "n3/:id", id: /\d+/ do
    scope id: /[a-z]+/ do
      get "live", to: "as#show"
    end
  end
  scope "n4/:id", id: /\d+/ do
    scope constraints: { id: /foo/ } do
      get "live", to: "as#show", constraints: { id: /[a-z]+/ }
    end
  end
  scope "n7/:id", constraints: { id: /\d+/ } do
    constraints(id: /[a-z]+/) { get "live", to: "as#show" }
    scope constraints: { id: /[a-z]+/ } do
      get "two", to: "as#show"
    end
    scope id: /[a-z]+/ do
      get "three", to: "as#show"
    end
    get "four", to: "as#show", id: /[a-z]+/
    get "five", to: "as#show", constraints: { id: /[a-z]+/ }
  end
  scope "m1/:id", constraints: { id: /\d+/ }, id: /[a-z]+/ do
    get "live", to: "as#show"
  end
  scope "m2/:id", id: /[a-z]+/, constraints: { id: /\d+/ } do
    get "live", to: "as#show"
  end
  get "v1/:id", to: "as#show", id: /[a-z]+/
  get "v2/:id" => "as#show", :id => /[a-z]+/
  get "v3/:id", to: "as#show", id: /[a-z]+/, constraints: { id: /\d+/ }
  scope "res/:id", constraints: { id: /\d+/ } do
    resources :cs, only: :show do
      member { get :ping, to: "as#show", id: /[a-z]+/ }
      get :pong, to: "as#show", on: :member
    end
  end
end
"##)
}

pub fn beside_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/as_controller.rb", r##"class AsController < ActionController::Base
  def index
    render plain: "a#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "a#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "a#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "a#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "a#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "a#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/bs_controller.rb", r##"class BsController < ActionController::Base
  def index
    render plain: "b#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "b#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "b#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "b#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "b#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "b#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/cs_controller.rb", r##"class CsController < ActionController::Base
  def index
    render plain: "c#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "c#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "c#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "c#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "c#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "c#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/ds_controller.rb", r##"class DsController < ActionController::Base
  def index
    render plain: "d#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "d#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "d#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "d#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "d#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "d#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/es_controller.rb", r##"class EsController < ActionController::Base
  def index
    render plain: "e#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "e#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "e#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "e#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "e#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "e#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/fs_controller.rb", r##"class FsController < ActionController::Base
  def index
    render plain: "f#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "f#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "f#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "f#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "f#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "f#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/gs_controller.rb", r##"class GsController < ActionController::Base
  def index
    render plain: "g#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "g#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "g#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "g#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "g#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "g#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("app/controllers/hs_controller.rb", r##"class HsController < ActionController::Base
  def index
    render plain: "h#index #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def show
    render plain: "h#show #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def edit
    render plain: "h#edit #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def new
    render plain: "h#new #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def sample
    render plain: "h#sample #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

  def custom
    render plain: "h#custom #{params[:id]} #{params[:ip]} #{params[:path]}"
  end

end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  get "/files/*path", to: "bs#show", constraints: { path: /\d+/ }
  resources :bs, only: :show, id: /[a-z]+/, constraints: { id: /\d+/ }
  resources :cs, only: :show, constraints: { id: /\d+/ }, id: /[a-z]+/
  resources :ds, only: [], path_names: { sample: "preview", edit: "aendern" } do
    get "sample", on: :member
    get :custom, on: :member
    member { get "edit", to: "ds#custom" }
  end
  resources :es, only: [], path_names: { sample: "preview" } do
    get :sample, on: :member
  end
  resources :fs, only: [] do
    new { get :show }
  end
  resources :gs, only: [:index] do
    member { root to: "gs#show", as: :detail }
  end
  scope only: :index do
    resources :hs, except: []
  end
  scope "(/r/:slug)" do
    root to: "bs#index", constraints: { slug: /[a-z]+/ }
  end
  get "/ua1", to: "as#custom", constraints: { user_agent: true }
  get "/ua2", to: "as#custom", constraints: { user_agent: false }
  concern :live do
    get "live", to: "as#custom", constraints: { host: /admin/, ip: /1\.1\.1\.1/ }
  end
  scope(":host") { concerns :live }
  concerns :live
  resources_path_names({ new: "neu" })
  resources :sections, controller: "as", only: [:new]
end
"##)
}

/// Optional segments in the helpers: the order positionals fill them in, and when the request or `default_url_options` gives one.
pub const OPTIONAL: &str = r##"/here 200 /notes /notes /pl/notes /pl/notes/1 /notes/1 /notes/1 /pl/notes/1 /pl/notes/1?page=2 /pl/notes/1.json /pl/notes/1/edit http://127.0.0.1/pl/notes/1 /topics /fr/topics /topics/4 /fr/topics/4 /fr/topics/4/posts/5 /fr/topics/4/posts/5 /topics/4/posts /p/osx /x/p/osx /icon/red/of/a /icon/of/a /icon/red/of/a
/en/here 200 /en/notes /notes /pl/notes /pl/notes/1 /notes/1 /en/notes/1 /pl/notes/1 /pl/notes/1?page=2 /pl/notes/1.json /pl/notes/1/edit http://127.0.0.1/pl/notes/1 /topics /fr/topics /topics/4 /fr/topics/4 /fr/topics/4/posts/5 /fr/topics/4/posts/5 /topics/4/posts /p/osx /x/p/osx /icon/red/of/a /icon/of/a /icon/red/of/a
/there 200 /notes /notes /pl/notes /pl/notes/1 /notes/1 /notes/1 /pl/notes/1 /pl/notes/1?page=2 /pl/notes/1.json /pl/notes/1/edit http://127.0.0.1/pl/notes/1 /topics /fr/topics /topics/4 /fr/topics/4 /fr/topics/4/posts/5 /fr/topics/4/posts/5 /topics/4/posts /p/osx /x/p/osx /icon/red/of/a /icon/of/a /icon/red/of/a
/fr/there 200 /notes /notes /pl/notes /pl/notes/1 /notes/1 /notes/1 /pl/notes/1 /pl/notes/1?page=2 /pl/notes/1.json /pl/notes/1/edit http://127.0.0.1/pl/notes/1 /topics /fr/topics /fr/topics/4 /fr/topics/4 /fr/topics/4/posts/5 /fr/topics/4/posts/5 /fr/topics/4/posts /p/osx /x/p/osx /icon/red/of/a /icon/of/a /icon/red/of/a
/own 200 /pl/notes /notes /en/notes /pl/notes/7 /en/notes/7 /pl/notes/7/edit /plains?locale=pl /plains?locale=pl&q=1 /plains/2?locale=pl /plains/2 /plains?locale=fr http://127.0.0.1/plains?locale=pl
"##;

pub const OPTIONAL_SCRIPT: &str = r##"%w[/here /en/here /there /fr/there /own].each do |path|
  env = { "REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => "", "HTTP_HOST" => "127.0.0.1", "SERVER_NAME" => "127.0.0.1", "SERVER_PORT" => "80",
          "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html" }
  status, body = Main.dispatch_core(env, StringIO.new(""))
  puts "#{path} #{status} #{body if status == 200}".rstrip
end
"##;

pub fn optional_app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/links_controller.rb", r##"class LinksController < ActionController::Base
  def index
    render plain: (notes + topics + others).join(" ")
  end

  private

  def notes
    [notes_path, notes_path(nil), notes_path("pl"), note_path("pl", 1), note_path(nil, 1), note_path(id: 1), note_path("pl", id: 1),
     note_path("pl", 1, page: 2), note_path("pl", 1, :json), edit_note_path("pl", 1), note_url("pl", 1)]
  end

  def topics
    [topics_path, topics_path("fr"), topic_path(id: 4), topic_path("fr", 4), topic_post_path("fr", 4, 5), topic_post_path("fr", 4, id: 5),
     topic_posts_path(topic_id: 4)]
  end

  def others
    [front_path(platform: "osx"), front_path("x", "osx"), icon_path("red", "a"), icon_path(nil, "a"), icon_path(name: "a", color: "red")]
  end
end
"##)
        .write("app/controllers/own_links_controller.rb", r##"class OwnLinksController < ActionController::Base
  def index
    render plain: [notes_path, notes_path(nil), notes_path("en"), note_path(7), note_path("en", 7), edit_note_path(7),
                   plains_path, plains_path(q: 1), plain_path(2), plain_path(2, locale: nil), plains_path(locale: "fr"), plains_url].join(" ")
  end

  def default_url_options
    { locale: "pl" }
  end
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  scope "(:locale)", locale: /en|pl/ do
    get "here", to: "links#index"
    get "own", to: "own_links#index"
    resources :notes, only: [:index, :show, :edit]
  end
  scope "(:tongue)" do
    get "there", to: "links#index"
    resources :topics, only: [:index, :show] do
      resources :posts, only: [:index, :show]
    end
  end
  scope "(:zone)" do
    scope "(p/:platform)" do
      get "/", to: "links#index", as: :front
    end
  end
  resources :plains, only: [:index, :show]
  get "icon(/:color)/of/:name", to: "links#index", as: :icon
end
"##)
}
