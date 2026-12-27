class UserOnlyPassword < ApplicationRecord
  self.table_name = "users"
  attribute :non_column_attr
  audited only: :password
end
