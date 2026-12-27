class OnCreateUpdate < ApplicationRecord
  self.table_name = "companies"
  audited on: [:create, :update]
end
