class OnCreateDestroyUser < ApplicationRecord
  self.table_name = "users"
  audited on: [:create, :destroy]
end
