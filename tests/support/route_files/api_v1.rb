Rails.application.routes.draw do
  namespace :api, format: "json" do
    root to: "v1/items#index"
    namespace :v1 do
      resources :items, only: [:index, :show]
      get "plain", to: "items#index"
      get "feed", to: "items#feed", format: "rss"
      get "loose", to: "items#feed", format: :xml
      get "strict", to: "items#feed", format: false
      get "inherits", to: "items#feed", format: nil
      get "links", to: "items#links"
    end
  end
  scope "both", defaults: { format: "xml" }, format: "json" do
    get "feed", to: "items#feed", as: :both_feed
  end
  scope "deflt", defaults: { format: "xml" } do
    root to: "items#feed", as: :deflt_root
  end
  scope "xmlonly", format: "json", constraints: { format: /xml/ } do
    get "feed", to: "items#feed", as: :xml_only_feed
    get "rss", to: "items#feed", format: "rss", as: :xml_only_rss
  end
  scope "xmlfirst", constraints: { format: /xml/ }, format: "json" do
    get "feed", to: "items#feed", as: :xml_first_feed
  end
end
