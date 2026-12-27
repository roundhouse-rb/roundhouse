class OnUpdateDestroy < ApplicationRecord
  self.table_name = "companies"
  audited on: [:update, :destroy]
end
