Rails.application.routes.draw do
  get "hidden", to: "items#third"
end
