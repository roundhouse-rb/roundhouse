class CustomLabel < ApplicationRecord
  belongs_to :shop, optional: true
  validates :title, presence: true
end
