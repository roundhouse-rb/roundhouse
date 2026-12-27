class UserRedactedPasswordCustomRedaction < ApplicationRecord
  self.table_name = "users"
  audited redacted: :password, redaction_value: ["My", "Custom", "Value", 7]
end
