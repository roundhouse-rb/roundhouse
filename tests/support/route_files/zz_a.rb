Rails.application.routes.draw do
  get "dup", to: "items#second"
  get "order", to: "items#second"
end
