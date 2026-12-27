class UserRedactedPassword < ApplicationRecord
  self.table_name = "users"
  audited redacted: :password
end
