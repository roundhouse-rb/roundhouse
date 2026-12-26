# file app/models/application_record.rb
class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
# file app/models/shop.rb
class Shop < ApplicationRecord
  validates :name, presence: true
end
# file app/models/label.rb
class Label < ApplicationRecord
  belongs_to :item, optional: true
end
# file app/models/trade.rb
module Trade
  def self.table_name_prefix = "trade_"
end
# file app/models/trade/maker.rb
class Trade::Maker < ApplicationRecord
end
# file app/models/item.rb
class Item < ApplicationRecord
  belongs_to :shop, optional: true
  belongs_to :backup, class_name: "Shop", optional: true
  belongs_to :coded, class_name: "Shop", foreign_key: :shop_code, primary_key: :code, optional: true
  belongs_to :maker, class_name: "Trade::Maker", optional: true
  belongs_to :unsaved, class_name: "Shop", autosave: false, optional: true
  belongs_to :kept, class_name: "Shop", autosave: nil, optional: true
  has_one :label
  accepts_nested_attributes_for :backup, :label, allow_destroy: true

  def build_maker(attrs = {})
    record = super
    record.name = "#{record.name} & co"
    record
  end

  def self.told
    yield.inspect
  rescue StandardError => e
    "#{e.class}: #{e.message}"
  end

  def self.asked
    [
      told { i = new(name: "a"); s = i.build_shop(name: "s"); [s.new_record?, i.shop.equal?(s), i.shop_id, i.save, i.shop_id == s.id, i.reload.shop.name] },
      told { i = new(name: "a"); s = i.build_shop; s.name = "later"; i.save!; [s.persisted?, i.shop.name] },
      told { i = create!(name: "a", shop: Shop.create!(name: "old")); i.build_shop(name: "new"); [i.shop.name, i.shop_id, i.shop_id_changed?, i.save, i.reload.shop.name, Shop.where(name: "old").count] },
      told { i = create!(name: "a"); s = i.create_shop(name: "c"); [s.persisted?, i.shop_id == s.id, i.changed?, find(i.id).shop_id] },
      told { i = create!(name: "a"); s = i.create_shop(name: ""); [s.persisted?, s.errors.full_messages, i.shop.equal?(s), i.shop_id] },
      told { create!(name: "a").create_shop!(name: "") },
      told { i = create!(name: "a"); s = i.create_shop!(name: "bang"); [s.name, i.shop_id == s.id] },
      told { i = create!(name: "a", shop: Shop.create!(name: "r1")); i.shop; Shop.find(i.shop_id).update!(name: "r2"); [i.shop.name, i.reload_shop.name, i.shop.name] },
      told { i = create!(name: "a", shop: Shop.create!(name: "r1")); i.shop; Shop.find(i.shop_id).update!(name: "r2"); [i.reset_shop, i.shop.name] },
      told { i = new(name: "a"); s = i.build_shop(name: "x") { |r| r.name += "!" }; [s.name, i.build_shop({ name: "h" }).name, i.build_shop("name" => "k").name] },
      told { i = new(name: "a"); i.build_shop(name: "gone"); i.reset_shop; [i.shop, i.save, Shop.where(name: "gone").count] },
      told { i = new(name: "a"); i.build_backup(name: "b"); i.save!; [i.backup_id == Shop.last.id, i.shop, i.reload.backup.name] },
      told { i = new(name: "a"); i.create_coded!(name: "k", code: "K-1"); i.save!; [i.shop_code, i.reload.coded.name] },
      told { i = new(name: "a"); s = i.build_coded(name: "k", code: "K-2"); [i.shop_code, i.save, s.persisted?, i.reload.coded.name] },
      told { i = new(name: "a"); s = i.build_coded(name: "k"); s.code = "K-3"; i.save!; [i.shop_code, i.reload.coded.name, i.coded.id == s.id] },
      told { i = new(name: "a", coded: Shop.new(name: "k", code: "K-4")); i.save!; [i.shop_code, i.reload.coded.name] },
      told { i = new(name: "a"); i.shop = Shop.new(id: 900, name: "own id"); [i.shop_id, i.save, i.reload.shop.name] },
      told { i = new(name: "a"); s = i.build_shop(name: "first"); s.save!; [i.shop_id, i.save, i.shop_id == s.id] },
      told { i = new(name: "a", unsaved: Shop.new(id: 5000, name: "n")); [i.unsaved.name, i.save, i.unsaved.persisted?, i.unsaved_id, Shop.exists?(5000)] },
      told { i = new(name: "a"); s = i.build_unsaved(name: "n"); [i.save, s.persisted?, i.unsaved_id, i.create_unsaved(name: "c").persisted?, i.unsaved.name] },
      told { i = new(name: "a"); s = i.build_kept(name: "n"); [i.save, s.persisted?, i.kept_id == s.id] },
      told { i = create!(name: "a"); i.backup_attributes = { name: "" }; i.reset_backup; [i.valid?, i.save, i.backup] },
      told { i = create!(name: "a"); i.backup_attributes = { name: "staged" }; i.reload_backup; [i.save, i.backup, Shop.where(name: "staged").count] },
      told { i = create!(name: "a", backup: Shop.create!(name: "stays")); i.backup_attributes = { id: i.backup_id, _destroy: "1" }; i.reset_backup; [i.save, i.reload.backup&.name] },
      told { i = create!(name: "a"); i.label_attributes = { text: "staged" }; i.reset_label; [i.save, i.label, Label.where(text: "staged").count] },
      told { i = create!(name: "a"); l = i.create_label!(text: "stays"); i.label_attributes = { id: l.id, _destroy: "1" }; i.reload_label; [i.save, i.reload.label&.text] },
      told { i = new(name: "a"); [i.build_maker(name: "m").name, i.save, i.maker.class.name, i.reload.maker.name] },
      told { %w[shop backup].map { |kind| new.send("build_#{kind}", name: kind).name } },
      told { %w[shop].map { |kind| new.send("build_" + kind, name: kind).name } },
      told { i = Gift.create!(name: "g"); [i.shop.name, i.shop_id == i.shop.id, i.create_backup(name: "gb").name] },
      told { [new.respond_to?(:build_shop), new.respond_to?(:reset_maker), Label.new.respond_to?(:build_nothing)] },
      told { i = create!(name: "a"); i.create_label!(text: "1"); [i.reset_label, i.label.text] }
    ]
  end
end
# file app/models/gift.rb
class Gift < Item
  before_validation :wrap

  def wrap
    build_shop(name: "wrapper") if shop.nil?
  end
end
