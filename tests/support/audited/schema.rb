ActiveRecord::Schema.define(version: 1) do
  create_table('audits', force: :cascade) do |t|
    t.string "action"
    t.integer "associated_id"
    t.string "associated_type"
    t.integer "auditable_id"
    t.string "auditable_type"
    t.json "audited_changes"
    t.string "comment"
    t.datetime "created_at"
    t.string "remote_address"
    t.string "request_uuid"
    t.integer "user_id"
    t.string "user_type"
    t.string "username"
    t.integer "version", default: 0
  end
  create_table "users", force: :cascade do |t|
    t.string "name"
  end
  create_table "shops", force: :cascade do |t|
    t.string "name"
    t.integer "status", default: 0
    t.decimal "rate", precision: 8, scale: 2
    t.boolean "open", default: true
    t.date "opened_on"
    t.string "secret"
    t.datetime "visited_at"
    t.datetime "hidden_at"
    t.datetime "created_at"
    t.datetime "updated_at"
  end
  create_table "bolts", primary_key: "code", force: :cascade do |t|
    t.string "name"
  end
  create_table "parts", force: :cascade do |t|
    t.integer "key"
    t.string "name"
  end
  create_table "items", force: :cascade do |t|
    t.integer "shop_id"
    t.string "label"
    t.integer "price"
    t.datetime "updated_at"
  end
end
