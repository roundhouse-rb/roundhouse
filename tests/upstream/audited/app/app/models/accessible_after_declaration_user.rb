class AccessibleAfterDeclarationUser < ApplicationRecord
  self.table_name = "users"
  audited
end
