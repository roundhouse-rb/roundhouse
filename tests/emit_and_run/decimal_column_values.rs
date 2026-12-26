//! A decimal column is a BigDecimal on CRuby, or an Integer where its scale is 0: the value, its JSON, its aggregates and
//! what a validation holds it against, each as Rails 8.1.4.1 prints it.

use super::emit_and_run;

const MODEL: &str = r##"class Item < ApplicationRecord
  validates :price, numericality: { greater_than: 1, less_than: 10 }, allow_nil: true

  def self.rows
    out = []
    a = Item.create!(price: "1.24", rate: "0.1", whole: 3, name: "a")
    b = Item.create!(price: "2.5", rate: "0.2", whole: 4, name: "a")
    a = Item.find(a.id)
    out << a.as_json(only: [ :price, :whole ]).inspect
    out << a.as_json.except("id").inspect
    out << a.to_json(only: [ :price, :rate ])
    out << Item.group(:price).count.inspect
    out << Item.where(name: "a").sum(:price).inspect
    out << Item.order(price: :desc).pluck(:price).inspect
    a.price = "1.339"
    out << [ a.price_was, a.price_changed?, a.changes["price"] ].inspect
    out << [ a.price?, Item.new.price?, Item.new(price: 0).price? ].inspect
    out << a.valid?.inspect
    a.price = "9.999"
    out << [ a.valid?, a.errors.full_messages ].inspect
    a.price = "abc"
    out << [ a.valid?, a.errors.full_messages ].inspect
    a.price = "1.001"
    out << [ a.valid?, a.errors.full_messages ].inspect
    out << (b.price + b.rate).to_s
    out << (b.price * 2 > 4.9).inspect
    out << b.price.to_f.inspect
    out << [ b.price, b.whole ].max.to_s
    out << "#{b.price}/#{b.rate}/#{b.whole}"
    out << (b.price || 0).to_s
    out << (b.whole + 1).inspect
    out << (b.price.zero? ? "zero" : "some")
    out << b.price.round(1).to_s
    out << b.price.floor.inspect
    out << Item.where(name: "a").map { |i| i.price }.sum.to_s
    out << Item.where(price: 2..3).count.inspect
    c = b.dup
    out << [ c.price, c.changed? ].inspect
    b.update!(price: b.price + 1)
    out << b.saved_changes["price"].inspect
    out << Item.maximum(:price).inspect
    out << Item.order(:price).first.price.to_s
    out << b.price.to_i.inspect
    out
  end
end
"##;

/// What the same class answers on Rails.
const RAILS: &str = r##"{"price" => "1.24", "whole" => 3}
{"price" => "1.24", "rate" => "0.1", "whole" => 3, "name" => "a"}
{"price":"1.24","rate":"0.1"}
{0.124e1 => 1, 0.25e1 => 1}
0.374e1
[0.25e1, 0.124e1]
[0.124e1, true, [0.124e1, 0.134e1]]
[true, false, false]
true
[false, ["Price must be less than 10"]]
[false, ["Price is not a number"]]
[false, ["Price must be greater than 1"]]
2.7
true
2.5
4
2.5/0.2/4
2.5
5
some
2.5
2
3.74
1
[0.25e1, true]
[0.25e1, 0.35e1]
0.35e1
1.24
3
"##;

#[test]
fn a_decimal_column_answers_as_on_rails() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"items\", force: :cascade do |t|\n    t.decimal \"price\", precision: 8, scale: 2\n    t.decimal \"rate\"\n    t.decimal \"whole\", precision: 8\n    t.string \"name\"\n  end\n\n  create_table \"articles\"",
        )
        .write("app/models/item.rb", MODEL)
        .run_ruby("puts Item.rows");
    run.assert_passes();
    assert_eq!(run.stdout, RAILS);
}

#[test]
fn a_decimal_keeps_digits_a_float_would_lose() {
    let run = super::decimal_scale_app::app().run_ruby(
        r##"a = Item.create!(rate: "0.1", price: 1)
b = Item.create!(rate: "0.2", price: 1)
total = Item.find(a.id).rate + Item.find(b.id).rate
raise total.inspect unless total == BigDecimal("0.3") && total.is_a?(BigDecimal)
raise Item.new(price: "abc").price.inspect unless Item.new(price: "abc").price == 0
raise "nil" unless Item.new(price: " ").price.nil?
puts "the digits stay"
"##,
    );
    run.assert_passes();
    assert!(run.stdout.contains("the digits stay"), "{}", run.stdout);
}

/// Each line is what Rails 8.1.4.1 prints for the same class and rows.
#[test]
fn a_decimal_keeps_its_digits_and_scale_past_the_writer() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"bills\", force: :cascade do |t|\n    t.decimal \"price\", precision: 20, scale: 2\n    t.decimal \"fee\", precision: 8, scale: 2, default: \"1.25\"\n    t.decimal \"own\", precision: 8, scale: 2\n    t.string \"name\"\n  end\n\n  create_table \"articles\"",
        )
        .write(
            "app/models/bill.rb",
            r#"class Bill < ApplicationRecord
  attribute :own, :decimal

  def fee=(value)
    super(value)
  end

  def self.rows
    Bill.create!(price: "123456789012.34", name: "a")
    Bill.create!(price: 1, name: "a")
    first = Bill.order(:id).first
    out = [ Bill.sum(:price).to_s, Bill.group(:name).sum(:price).inspect, Bill.where(name: "z").sum(:price).inspect ]
    out << [ Bill.new.fee, first.fee, Bill.new(own: "1.239").own ].inspect
    Bill.connection.execute("UPDATE bills SET fee = 1.239 WHERE id = #{first.id}")
    out << [ Bill.find(first.id).fee, Bill.where(id: first.id).pluck(:fee), Bill.select(:id, :fee).find(first.id).fee ].inspect
    out << Bill.group(:fee).count.keys.sort.inspect
    out
  end
end
"#,
        )
        .run_ruby("puts Bill.rows");
    run.assert_passes();
    assert_eq!(
        run.stdout,
        "123456789013.34\n{\"a\" => 0.12345678901334e12}\n0.0\n[0.125e1, 0.125e1, 0.1239e1]\n[0.124e1, [0.124e1], 0.124e1]\n[0.124e1, 0.125e1]\n"
    );
}
