class OnCreateDestroy < ApplicationRecord
  self.table_name = "companies"
  audited on: [:create, :destroy]
end
