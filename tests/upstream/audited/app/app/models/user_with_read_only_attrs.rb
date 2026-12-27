class UserWithReadOnlyAttrs < ApplicationRecord
  self.table_name = "users"
  audited
  enum :status, {active: 0, reliable: 1, banned: 2}
end
