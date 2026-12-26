ActiveRecord::Schema.define do
  create_table(:items) { |t| t.string :name; t.integer :rank; t.datetime :at }
end
