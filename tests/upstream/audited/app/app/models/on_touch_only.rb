class OnTouchOnly < ApplicationRecord
  self.table_name = "users"
  audited on: [:touch]
end
