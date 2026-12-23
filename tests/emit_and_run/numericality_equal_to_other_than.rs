use super::emit_and_run;

/// `numericality: { equal_to: N }` and `other_than: N`, N a number
/// literal or an Integer constant of the model, in the `validates` hash
/// and in `validates_numericality_of`. Both keys were a reported gap and
/// the call was refused. Answers are Rails 8.1.4's for the same model
/// and records.
const MODEL: &str = r#"class Item < ApplicationRecord
  FREE = 0
  validates :price, numericality: { equal_to: FREE }
  validates :qty, numericality: { other_than: 0 }
  validates :code, numericality: { greater_than: 0, other_than: 13 }, allow_nil: true
  validates_numericality_of :size, equal_to: 2, allow_nil: true
end
"#;

const SCHEMA: &str = r#"ActiveRecord::Schema.define do
  create_table "items", force: :cascade do |t|
    t.float "price"
    t.integer "qty"
    t.integer "code"
    t.integer "size"
  end
end
"#;

#[test]
fn equal_to_and_other_than_match_rails() {
    let run = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("db/schema.rb", SCHEMA)
        .write("app/models/item.rb", MODEL)
        .run_ruby(
            r#"def errors_for(**attrs)
  i = Item.new(**attrs)
  i.valid?
  i.errors.to_a
end
got = [
  errors_for(price: 0, qty: 1, code: nil, size: nil),
  errors_for(price: 0.0, qty: -2, code: 7, size: 2),
  errors_for(price: 1.5, qty: 0, code: 13, size: 3),
  errors_for(price: nil, qty: nil, code: 0),
]
want = [
  [],
  [],
  ["Price must be equal to 0", "Qty must be other than 0", "Code must be other than 13", "Size must be equal to 2"],
  ["Price is not a number", "Qty is not a number", "Code must be greater than 0"],
]
raise "errors: #{got.inspect}" unless got == want
puts "equal_to and other_than passed"
"#,
        );
    run.assert_passes();
    assert!(run.stdout.contains("equal_to and other_than passed"), "{}", run.stdout);
}
