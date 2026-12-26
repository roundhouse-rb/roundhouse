//! An app whose table has decimal columns with a scale, without one and without a precision, and the answers Rails 8.1.4.1
//! gives for them (as Floats, which a decimal column is here).

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"items\", force: :cascade do |t|\n    t.decimal \"price\", precision: 8, scale: 2\n    t.decimal \"rate\"\n    t.decimal \"whole\", precision: 8\n    t.string \"name\"\n  end\n\n  create_table \"articles\"",
        )
        .write(
            "app/models/item.rb",
            r##"class Item < ApplicationRecord
  def self.stored(id)
    Item.find(id).price
  end

  def self.priced(value)
    Item.where(price: value).count
  end

  def self.named_by_price(value)
    found = Item.find_by(price: value)
    found.nil? ? "none" : found.name.to_s
  end

  def self.made_by_price(value)
    before = Item.count
    Item.find_or_create_by!(price: value)
    Item.count - before
  end

  def self.answers(name)
    of = Item.where(name: name)
    item = of.order(:id).first
    out = [ of.sum(:price).to_s, of.sum(:whole).to_s, of.minimum(:price).to_s, of.maximum(:price).to_s ]
    out << of.order(:id).pluck(:price).map { |price| price.to_s }.join(" ")
    out << of.group(:name).sum(:price).map { |key, total| "#{key}=#{total}" }.join(" ")
    out << Item.where(name: "nobody").sum(:price).to_s
    out << ActiveSupport::JSON.encode(item.as_json(only: [ :price, :whole ]))
    out << ActiveSupport::JSON.encode({ "p" => item.price })
    out << [ item.price?, Item.new(price: 0).price?, Item.new.price? ].inspect
    out
  end

  def self.bulk_price(id, value)
    Item.where(id: id).update_all(price: value)
    stored(id)
  end
end
"##,
        )
}

pub const SCRIPT: &str = r##"def same(label, got, want)
  raise "#{label}: #{got.inspect}, not #{want.inspect}" unless got == want
end
item = Item.new(price: "1.239", rate: "1.239", whole: "3.9", name: "a")
same "new", [item.price, item.rate, item.whole], [1.24, 1.239, 3.0]
item.save!
same "stored", Item.stored(item.id), 1.24
item = Item.find(item.id)
item.price = 1.2399
same "unchanged", item.changed?, false
{ "1.235" => 1.24, "1.245" => 1.25, "-1.005" => -1.01, "2.675" => 2.68, "9.999" => 10.0 }.each do |text, want|
  same text, Item.new(price: text).price, want
end
same "blank", Item.new(price: "").price, nil
same "where text", Item.priced("1.239"), 1
same "where float", Item.priced(1.2401), 1
same "where list", Item.priced(["1.239", 9.0]), 1
same "where range", Item.priced(1.239..1.3), 1
same "where past", Item.priced(1.246..1.3), 0
same "find_by", Item.named_by_price("1.239"), "a"
same "find_or_create_by", Item.made_by_price("1.239"), 0
item.update_columns(price: "2.519")
same "update_columns", [item.price, Item.stored(item.id)], [2.52, 2.52]
item[:price] = "2.549"
same "[]=", item.price, 2.55
same "update_all", Item.bulk_price(item.id, "2.539"), 2.54
puts "decimals keep their scale"
"##;
