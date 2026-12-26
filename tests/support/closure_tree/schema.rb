ActiveRecord::Schema.define do
  create_table(:regions) { |t| t.string :name; t.integer :parent_id }
  create_table(:region_hierarchies, id: false) { |t| t.integer :ancestor_id, null: false; t.integer :descendant_id, null: false; t.integer :generations, null: false }
  create_table(:books) { |t| t.string :title; t.string :kind; t.integer :shelf_id }
  create_table(:shelves) { |t| t.string :label; t.integer :above_id }
  create_table(:shelf_hierarchies, id: false) { |t| t.integer :ancestor_id, null: false; t.integer :descendant_id, null: false; t.integer :generations, null: false }
end
