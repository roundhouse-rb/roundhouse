class NoAttributeProtectionUser < ApplicationRecord
  self.table_name = "users"
  audited
end
