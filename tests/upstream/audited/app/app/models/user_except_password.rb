class UserExceptPassword < ApplicationRecord
  self.table_name = "users"
  audited except: :password
end
