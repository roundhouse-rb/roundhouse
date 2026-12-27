class Owner < ApplicationRecord
  self.table_name = "users"
  audited
  has_associated_audits
  has_many :companies, class_name: "OwnedCompany", dependent: :destroy
  accepts_nested_attributes_for :companies
  enum :status, {active: 0, reliable: 1, banned: 2}
end
