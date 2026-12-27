class AccessibleBeforeDeclarationUser < ApplicationRecord
  self.table_name = "users"
  audited
end
