class Shop < ApplicationRecord
  enum :timezone, { "Uganda" => "ug", "Kenya" => "ke", "Ghana" => "gh" }.sort.to_h
  enum :country, timezones, prefix: true
  enum :level, { low: 1, high: 5 }
  enum :past_level, self.levels, prefix: :was
  has_one :shop_label, dependent: :destroy
  has_one :staff_label
  accepts_nested_attributes_for :staff_label

  def told = [timezone, country, country_Kenya?, country_Ghana?, level, past_level, was_low?, was_high?]
  def self.kept = [countries, past_levels, country_Kenya.count, was_high.count]
  def label_afresh = self.shop_label = ShopLabel.new(title: "first")
end
