class UserMultipleRedactedAttributes < ApplicationRecord
  self.table_name = "users"
  audited redacted: [:password, :ssn]
end
