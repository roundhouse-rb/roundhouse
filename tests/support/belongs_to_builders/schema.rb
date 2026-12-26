ActiveRecord::Schema.define(version: 1) do
  create_table "shops", force: :cascade do |t|
    t.string "name"
    t.string "code"
  end
  create_table "items", force: :cascade do |t|
    t.string "type"
    t.string "name"
    t.integer "shop_id"
    t.integer "backup_id"
    t.string "shop_code"
    t.integer "maker_id"
    t.integer "unsaved_id"
    t.integer "kept_id"
  end
  create_table "labels", force: :cascade do |t|
    t.string "text"
    t.integer "item_id"
  end
  create_table "trade_makers", force: :cascade do |t|
    t.string "name"
  end
end
