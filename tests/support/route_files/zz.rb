Rails.application.routes.draw do
  get "dup", to: "items#third"
  get "order", to: "items#third"
  get "num/:id", to: "items#show", constraints: { id: ITEM_ID }
end
