use super::emit_and_run;

/// Rails 8.1.4.1's answers for the same models and rows.
#[test]
fn associated_and_missing_answer_as_rails() {
    let script = r##"one = Post.create!(title: "one")
two = Post.create!(title: "two")
3.times { |i| Note.create!(post_id: one.id, body: i.to_s) }
Current.tenant = 2
Doc.create!(post_id: two.id, tenant: 2)
Current.tenant = 1
got = { joined: Probe.joined_notes, with: Probe.with_notes, without: Probe.without_notes }
got[:with_docs] = begin; Probe.with_docs; rescue ArgumentError; "refused"; end
got[:without_docs] = begin; Probe.without_docs; rescue ArgumentError; "refused"; end
tag = Probe.make_tag
got[:tag] = [tag.persisted?, Audit.count]
want = { joined: 3, with: ["one"], without: ["two"], with_docs: "refused", without_docs: "refused", tag: [false, 0] }
raise "got #{got.inspect}" unless got == want
puts "associated passed"
"##;
    let run = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"posts\", force: :cascade do |t|\n    t.string \"title\"\n  end\n  create_table \"notes\", force: :cascade do |t|\n    t.integer \"post_id\"\n    t.string \"body\"\n  end\n  create_table \"docs\", force: :cascade do |t|\n    t.integer \"post_id\"\n    t.integer \"tenant\"\n  end\n  create_table \"audits\", force: :cascade do |t|\n    t.string \"what\"\n  end\n  create_table \"tags\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("app/models/current.rb", "class Current < ActiveSupport::CurrentAttributes\n  attribute :tenant\nend\n")
        .write("app/models/post.rb", "class Post < ApplicationRecord\n  has_many :notes\n  has_many :docs\nend\n")
        .write("app/models/note.rb", "class Note < ApplicationRecord\n  belongs_to :post\nend\n")
        .write("app/models/doc.rb", "class Doc < ApplicationRecord\n  belongs_to :post\n  default_scope { where(tenant: Current.tenant) }\nend\n")
        .write("app/models/audit.rb", "class Audit < ApplicationRecord\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\n  validates :name, presence: true\nend\n")
        .write("app/models/probe.rb", "class Probe\n  def self.joined_notes\n    Post.joins(:notes).where.associated(:notes).to_a.length\n  end\n\n  def self.with_notes\n    Post.where.associated(:notes).distinct.order(:id).pluck(:title)\n  end\n\n  def self.without_notes\n    Post.where.missing(:notes).order(:id).pluck(:title)\n  end\n\n  def self.with_docs\n    Post.where.associated(:docs).order(:id).pluck(:title)\n  end\n\n  def self.without_docs\n    Post.where.missing(:docs).order(:id).pluck(:title)\n  end\n\n  def self.make_tag\n    Tag.create_or_find_by(name: \"x\") do |t|\n      Audit.create!(what: \"tried\")\n      t.name = nil\n    end\n  end\nend\n")
        .run_ruby(script);
    run.assert_passes();
    assert!(run.stdout.contains("associated passed"), "{}", run.stdout);
}
