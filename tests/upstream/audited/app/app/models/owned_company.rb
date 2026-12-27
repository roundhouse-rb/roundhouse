class OwnedCompany < ApplicationRecord
  self.table_name = "companies"
  belongs_to :owner, class_name: "Owner", touch: true
  audited associated_with: :owner
end
