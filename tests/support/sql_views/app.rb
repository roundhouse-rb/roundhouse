# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/models/shop.rb
class Shop < ApplicationRecord
  has_many :shop_visits
end
# file app/models/visit.rb
class Visit < ApplicationRecord
end
# file app/models/shop_total.rb
class ShopTotal < ApplicationRecord
  self.primary_key = "id"
end
# file app/models/shop_visit.rb
class ShopVisit < ApplicationRecord
  belongs_to :shop
  scope :tier_of, ->(tier) { where(tier: tier) }

  def label = "#{name}/#{tier}/#{visit_id.present?}/#{short}"

  def self.asked
    a = Shop.create!(name: "a", tier: 1)
    b = Shop.create!(name: "b", tier: 2)
    closed = Shop.create!(name: "closed", tier: 2)
    Visit.create!(shop_id: a.id, short: true, created_at: Time.utc(2025, 1, 2))
    Visit.create!(shop_id: b.id, short: false, created_at: Time.utc(2025, 1, 3))
    Visit.create!(shop_id: b.id, short: true, created_at: Time.utc(2025, 1, 4))
    Visit.create!(shop_id: closed.id, short: true, created_at: Time.utc(2025, 1, 5))
    [
      [count, order(:visit_id).map(&:label)],
      [tier_of(2).order(:visit_id).pluck(:name, :short), group(:tier).count],
      [a.shop_visits.count, order(:visit_id).last.shop.name, order(:visit_id).first.created_at.year],
      [where(short: true).where("created_at > ?", Time.utc(2025, 1, 3)).count, primary_key],
      [ShopTotal.order(:id).map { |t| [t.name, t.visits_count] }, ShopTotal.primary_key, ShopTotal.find(b.id).visits_count],
      [ShopTotal.sum(:visits_count), ShopTotal.where(visits_count: 1).order(:id).pluck(:name)]
    ].map(&:inspect)
  end
end
