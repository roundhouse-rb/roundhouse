//! Where a route's options and its scopes' meet, as ActionDispatch 8.1.4 settles it: `only:`/`except:`, `via:` beside a request
//! constraint, a scope's requirement for a glob, `path_names`, and a root in a resource's block.

use super::emit_and_run;

const EXPECTED: &str = r##"GET /bs  200 bs#index
GET /bs/1  200 bs#show 1
GET /bs/new  200 bs#new
POST /bs  200 bs#create
GET /submit ok 404 
POST /submit ok 200 as#show 
POST /submit no 404 
GET /both ok 200 as#show 
POST /both ok 200 as#show 
PUT /both ok 404 
GET /both no 404 
GET /things/neu  200 things#show neu
GET /things/new  200 things#new
GET /posts/3  200 as#show 3
GET /authors/1/posts/3  404 
GET /widgets/4  404 
GET /widgets/4/extra  200 as#show 4
GET /b  200 bs#show 
GET /b/new  200 bs#new
GET /nones  404 
GET /nones/1  404 
GET /extras/new  200 bs#new
GET /extras/make  404 
GET /made/make  200 bs#new
GET /made/new  404 
GET /g/12  200 as#show 
GET /g/abc  200 as#show 
GET /gg/abc/x  200 as#show 
GET /gg/1/x  200 as#show 
GET /gi/abc/x  404 
GET /gi/1/x  200 as#show 
GET /gk/abc  200 as#show 
GET /gk/1  200 as#show 
GET /gm/abc/x  404 
GET /gm/1/x  200 as#show 
"##;

const SCRIPT: &str = r##"require "stringio"
ActionController::Base.allow_forgery_protection = false
[["GET", "/bs"], ["GET", "/bs/1"], ["GET", "/bs/new"], ["POST", "/bs"], ["GET", "/submit", "ok"], ["POST", "/submit", "ok"], ["POST", "/submit", "no"], ["GET", "/both", "ok"], ["POST", "/both", "ok"], ["PUT", "/both", "ok"], ["GET", "/both", "no"], ["GET", "/things/neu"], ["GET", "/things/new"], ["GET", "/posts/3"], ["GET", "/authors/1/posts/3"], ["GET", "/widgets/4"], ["GET", "/widgets/4/extra"], ["GET", "/b"], ["GET", "/b/new"], ["GET", "/nones"], ["GET", "/nones/1"], ["GET", "/extras/new"], ["GET", "/extras/make"], ["GET", "/made/make"], ["GET", "/made/new"], ["GET", "/g/12"], ["GET", "/g/abc"], ["GET", "/gg/abc/x"], ["GET", "/gg/1/x"], ["GET", "/gi/abc/x"], ["GET", "/gi/1/x"], ["GET", "/gk/abc"], ["GET", "/gk/1"], ["GET", "/gm/abc/x"], ["GET", "/gm/1/x"]].each do |verb, path, ua|
  env = { "REQUEST_METHOD" => verb, "PATH_INFO" => path, "SCRIPT_NAME" => "", "QUERY_STRING" => "", "HTTP_HOST" => "x", "SERVER_NAME" => "x", "SERVER_PORT" => "80", "REMOTE_ADDR" => "1.1.1.1", "CONTENT_LENGTH" => "0", "HTTP_ACCEPT" => "text/html", "rack.url_scheme" => "http", "rack.input" => StringIO.new("") }
  env["HTTP_USER_AGENT"] = ua if ua
  s, _, b = Main.run_rack(env); t = +""; b.each { |c| t << c }
  puts "#{verb} #{path} #{ua} #{s} #{t if s == 200}"
rescue Exception => e
  puts "#{verb} #{path} #{ua} RAISED #{e.class}"
end
"##;

#[test]
fn a_scope_and_its_routes_settle_their_options_as_rails_does() {
    let run = emit_and_run::empty_app()
        .write("app/controllers/as_controller.rb", r##"class AsController < ActionController::Base
  def index = render(plain: "as#index")
  def show = render(plain: "as#show #{params[:id]}")
  def new = render(plain: "as#new")
  def create = render(plain: "as#create")
end
"##)
        .write("app/controllers/bs_controller.rb", r##"class BsController < ActionController::Base
  def index = render(plain: "bs#index")
  def show = render(plain: "bs#show #{params[:id]}")
  def new = render(plain: "bs#new")
  def create = render(plain: "bs#create")
end
"##)
        .write("app/controllers/things_controller.rb", r##"class ThingsController < ActionController::Base
  def index = render(plain: "things#index")
  def show = render(plain: "things#show #{params[:id]}")
  def new = render(plain: "things#new")
  def create = render(plain: "things#create")
end
"##)
        .write("config/routes/extra.rb", r##"Rails.application.routes.draw do
  resources :extras, controller: "bs", only: :new
end
"##)
        .write("config/routes.rb", r##"Rails.application.routes.draw do
  scope only: :index do
    scope except: [] do
      resources :bs
    end
  end
  match "/submit", to: "as#show", via: :post, constraints: { user_agent: "ok" }
  match "/both", to: "as#show", via: [:get, :post], constraints: { user_agent: "ok" }
  resources :things, only: [:new, :show]
  resources :authors, only: [] do
    resources :posts, shallow: true, only: [] do
      member { root to: "as#show" }
    end
  end
  resources :widgets, only: [] do
    member do
      scope :extra do
        root to: "as#show"
      end
    end
  end
  scope only: :show do
    scope except: [] do
      resource :b, controller: "bs"
    end
    scope only: [] do
      resources :nones, controller: "bs"
    end
  end
  scope path_names: { new: "make" } do
    load Rails.root.join("config/routes/extra.rb")
    resources :made, controller: "bs", only: :new
  end
  scope "gg/*path", constraints: { path: /\d+/ } do
    get "x", to: "as#show"
  end
  scope "gi/*path" do
    get "x", to: "as#show", constraints: { path: /\d+/ }
  end
  scope constraints: { rest: /\d+/ } do
    get "gk/*rest", to: "as#show"
  end
  scope "gm/*rest", rest: /\d+/ do
    get "x", to: "as#show"
  end
  scope "g/*path", constraints: { path: /\d+/ } do
    root to: "as#show"
  end
end
"##)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains(EXPECTED), "{}", run.stdout);
}
