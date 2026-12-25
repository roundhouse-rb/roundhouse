LINES = []
shop = Shop.create!(timezone: "Kenya", country: "Kenya", level: :high, past_level: "low")
LINES << shop.told.inspect
shop.was_high!
shop.country_Ghana!
LINES << Shop.find(shop.id).told.inspect << Shop.kept.inspect
shop.label_afresh
first = shop.shop_label
LINES << [first.persisted?, first.shop_id == shop.id, first.type, first.shop.equal?(shop)].inspect
shop.shop_label = ShopLabel.new(title: "second")
LINES << [CustomLabel.count, Shop.find(shop.id).shop_label.title].inspect
shop.staff_label = StaffLabel.new(title: "a")
old = shop.staff_label
shop.staff_label = StaffLabel.new(title: "b")
LINES << [StaffLabel.count, StaffLabel.find(old.id).shop_id, Shop.find(shop.id).staff_label.shout].inspect
begin
  shop.staff_label = StaffLabel.new
rescue ActiveRecord::RecordNotSaved => e
  LINES << [e.message, Shop.find(shop.id).staff_label.title].inspect
end
built = Shop.new(level: :low)
built.shop_label = ShopLabel.new(title: "held")
LINES << [built.shop_label.persisted?, CustomLabel.count].inspect
built.save!
LINES << [built.shop_label.persisted?, Shop.find(built.id).shop_label.title, CustomLabel.count].inspect
shop.shop_label = nil
LINES << [ShopLabel.where(shop_id: shop.id).count, shop.shop_label.nil?].inspect
