//! CRuby ActiveRecord overlay runtime parity:
//! - `ErrorMessages#add(attribute, type = :invalid, **options)` and `#clear` /
//!   `#full_messages` for unlowered `errors.add` calls (e.g. `message:` kwarg
//!   beside a symbolic type, or dynamic attribute names).
//! - `ActiveRecord::Base#destroyed_by_association` accessor for destroy
//!   callbacks checking `unless destroyed_by_association`.
//! - `ActiveRecord::Relation#select(*specs, &block)` delegating block forms
//!   with no column specs to `to_a.select(&block)` while keeping SQL column
//!   projection and empty-arg `ArgumentError`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const ARTICLE_PATCH: &str = r##"class Article < ApplicationRecord
  validate :check_title_url
  after_destroy :note_destroy

  attr_reader :destroy_noted

  def add_dynamic_error(attr, msg)
    errors.add(attr, msg)
  end

  private
    def check_title_url
      if title == "bad-url"
        errors.add(:title, :invalid, message: "must start with https://")
      end
    end

    def note_destroy
      @destroy_noted = !destroyed_by_association
    end
"##;

#[test]
fn cruby_ar_errors_add_relation_select_block_and_destroyed_by_association() {
    let run = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            ARTICLE_PATCH,
        )
        .run_ruby(
            r##"
# 1. errors.add with symbolic type + message: kwarg
bad = Article.new(title: "bad-url", body: "valid body text")
raise "expected invalid" if bad.valid?
raise "expected title error: #{bad.errors[:title].inspect}" unless bad.errors[:title] == ["must start with https://"]
raise "expected full_messages: #{bad.errors.full_messages.inspect}" unless bad.errors.full_messages == ["Title must start with https://"]
detail = bad.error_details.find { |d| d.attribute == "title" }
raise "expected symbolic detail" unless detail && detail.symbolic && detail.kind == "invalid" && detail.optionless

# Dynamic attribute name + :base + clear
bad.add_dynamic_error(:base, "overall problem")
raise "expected base error: #{bad.errors[:base].inspect}" unless bad.errors[:base] == ["overall problem"]
raise "expected bare base full message: #{bad.errors.to_a.inspect}" unless bad.errors.include?("overall problem")
bad.errors.clear
raise "expected clear to empty errors and details" unless bad.errors.empty? && bad.error_details.empty?

# 2. ActiveRecord::Relation#select with a block vs column projection
a1 = Article.create!(title: "Alpha", body: "valid body one")
a2 = Article.create!(title: "Beta", body: "valid body two")
picked = Article.order(:id).select { |a| a.title == "Beta" }
raise "expected block select to filter: #{picked.map(&:title).inspect}" unless picked.map(&:title) == ["Beta"]
projected = Article.select(:id, :title).order(:id).to_a
raise "expected SQL select projection: #{projected.map(&:title).inspect}" unless projected.map(&:title) == ["Alpha", "Beta"]

raised_empty = false
begin
  Article.all.select
rescue ArgumentError
  raised_empty = true
end
raise "expected ArgumentError on bare select without block or columns" unless raised_empty

# 3. destroyed_by_association accessor on destroy callbacks
raise "expected nil destroyed_by_association before destroy" unless a1.destroyed_by_association.nil?
a1.destroy!
raise "expected destroy callback to see nil destroyed_by_association" unless a1.destroy_noted == true
a2.destroyed_by_association = :parent_assoc
a2.destroy!
raise "expected destroy callback to see assigned destroyed_by_association" unless a2.destroy_noted == false

puts "ar cruby overlay ok"
"##,
        );
    run.assert_passes();
    assert_eq!(run.stdout, "ar cruby overlay ok\n");
}
