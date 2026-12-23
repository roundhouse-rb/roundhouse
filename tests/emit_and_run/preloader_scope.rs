use super::emit_and_run;

/// `Preloader.new(scope:)` on associations whose rows do not hold the owner's key, or hold more than it.
#[test]
fn a_preload_scope_reaches_a_through_association_and_refuses_a_scoped_has_one() {
    let script = r##"a = Garden.create!(name: "a")
b = Garden.create!(name: "b")
bed_b = Bed.create!(garden_id: b.id)
bed_a = Bed.create!(garden_id: a.id)
Plant.create!(bed_id: bed_a.id, kind: "rose", garden_id: b.id)
Plant.create!(bed_id: bed_b.id, kind: "rose", garden_id: a.id)
Plant.create!(bed_id: bed_b.id, kind: "fern", garden_id: a.id)
gardens = Garden.order(:id).to_a
Loads.plants(gardens, "rose")
got = gardens.map { |g| g.plants.map { |p| [p.bed_id, p.kind] } }
raise "through: #{got.inspect}" unless got == [[[bed_a.id, "rose"]], [[bed_b.id, "rose"]]]
raise "not loaded" unless gardens.all?(&:plants_loaded?)

Gate.create!(garden_id: a.id, open: true, name: "front")
begin
  Loads.gate(Garden.order(:id).to_a, "back")
  raise "a scoped has_one was answered"
rescue NotImplementedError => e
  raise e.message unless e.message.include?("open_gate")
end
puts "preloader scope passed"
"##;
    let run = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"gardens\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"beds\", force: :cascade do |t|\n    t.integer \"garden_id\"\n  end\n  create_table \"plants\", force: :cascade do |t|\n    t.integer \"bed_id\"\n    t.integer \"garden_id\"\n    t.string \"kind\"\n  end\n  create_table \"gates\", force: :cascade do |t|\n    t.integer \"garden_id\"\n    t.boolean \"open\"\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "app/models/garden.rb",
            "class Garden < ApplicationRecord\n  has_many :beds\n  has_many :plants, through: :beds\n  has_one :open_gate, -> { where(open: true) }, class_name: \"Gate\"\nend\n",
        )
        .write("app/models/bed.rb", "class Bed < ApplicationRecord\n  belongs_to :garden\n  has_many :plants\nend\n")
        .write("app/models/plant.rb", "class Plant < ApplicationRecord\n  belongs_to :bed\nend\n")
        .write("app/models/gate.rb", "class Gate < ApplicationRecord\n  belongs_to :garden\nend\n")
        .write(
            "app/models/loads.rb",
            "class Loads\n  def self.plants(gardens, kind)\n    ActiveRecord::Associations::Preloader.new(records: gardens, associations: :plants, scope: Plant.where(kind: kind)).call\n  end\n\n  def self.gate(gardens, name)\n    ActiveRecord::Associations::Preloader.new(records: gardens, associations: :open_gate, scope: Gate.where(name: name)).call\n  end\nend\n",
        )
        .run_ruby(script);
    run.assert_passes();
    assert!(run.stdout.contains("preloader scope passed"), "{}", run.stdout);
}
