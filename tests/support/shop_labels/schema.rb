ActiveRecord::Schema.define do
  create_table(:shops) { |t| t.string :timezone; t.string :country; t.integer :level; t.integer :past_level }
  create_table(:custom_labels) { |t| t.integer :shop_id; t.string :title; t.string :type }
end
