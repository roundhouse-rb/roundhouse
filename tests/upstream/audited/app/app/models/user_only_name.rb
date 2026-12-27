class UserOnlyName < ApplicationRecord
  self.table_name = "users"
  attribute :non_column_attr
  audited only: :name
end
