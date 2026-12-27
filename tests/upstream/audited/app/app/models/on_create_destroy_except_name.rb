class OnCreateDestroyExceptName < ApplicationRecord
  self.table_name = "companies"
  audited except: :name, on: [:create, :destroy]
end
