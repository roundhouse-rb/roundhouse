ActiveRecord::Schema.define do
  create_table(:users) { |t| t.string :status; t.string :name; t.datetime :updated_at }
  create_table(:items) { |t| t.string :name; t.datetime :updated_at }
  create_table(:notes) { |t| t.integer :post_id; t.integer :user_id }
  create_table(:posts) { |t| t.string :title; t.string :type; t.datetime :updated_at }
end
