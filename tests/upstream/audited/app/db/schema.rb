ActiveRecord::Schema.define(version: 1) do
  create_table "users" do |t|
    t.string "name"
    t.string "username"
    t.string "password"
    t.boolean "activated"
    t.integer "status", default: 0
    t.datetime "suspended_at"
    t.integer "logins", default: 0
    t.datetime "created_at"
    t.datetime "updated_at"
    t.string "favourite_device"
    t.integer "ssn"
    t.string "phone_numbers"
  end

  create_table "companies" do |t|
    t.string "name"
    t.integer "owner_id"
    t.string "type"
  end

  create_table "authors" do |t|
    t.string "name"
  end

  create_table "books" do |t|
    t.integer "authord_id"
    t.string "title"
  end

  create_table "audits" do |t|
    t.integer "auditable_id"
    t.string "auditable_type"
    t.integer "associated_id"
    t.string "associated_type"
    t.integer "user_id"
    t.string "user_type"
    t.string "username"
    t.string "action"
    t.json "audited_changes"
    t.integer "version", default: 0
    t.string "comment"
    t.string "remote_address"
    t.string "request_uuid"
    t.datetime "created_at"
  end

end
