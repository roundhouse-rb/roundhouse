ActiveRecord::Schema.define(version: 1) do
  create_table "items", force: :cascade do |t|
    t.string "name"
    t.integer "n"
    t.datetime "at"
    t.date "day"
    t.boolean "flag"
    t.decimal "price", precision: 8, scale: 2
  end
end
