//! `where(<polymorphic belongs_to>: value)` whose records only the run knows: a list, a relation, a called value, nil. Each
//! matches the rows of its records' types alone (`PolymorphicArrayValue`). `EXPECTED` is what ActiveRecord 8.1.4 prints.

use super::emit_and_run;

pub const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

pub const EXPECTED: &str = r##"list d,t
var d,d2
empty 
compact d
with_nil d,n
relation d
assoc d
all t,v
called d
called_nil n
scope d d2,t d,d2 n
through d
two d,t
not d2,v
not_rel t,v
find_by d2
finders d t nil
kinds au au nil 1
exists true false
count 2
built Vehicle true
destroyed d2,n,t,v
"##;

pub const KEYS_SCRIPT: &str = "KeyProbe.run\nputs \"probe passed\"\n";

/// A bare key, which names no type and matches any; what a record built from the condition takes; a type of the app's own
/// beside the association; and how often a called value is asked.
pub const KEYS_EXPECTED: &str = r##"int d,t
text d,t
local d,t
ints d,t
two d,d2,t
not_ints d2
not_int d2
mixed d,d2
nils n
not_nils d,d2,t
nil_build nil nil
one_build true "Depot"
many_build nil "Depot"
called_build true "Depot"
empty_or_plain d
empty_count 0
asked d 1
typed_find nil
typed_find_same d
typed_where 
typed_list t
typed_first 
bool 
"##;

pub const FINDERS_SCRIPT: &str = "FinderProbe.run\nputs \"probe passed\"\n";

/// Each way to delete or find by the condition: from the model, an association and a chain.
pub const FINDERS_EXPECTED: &str = r##"destroy_by d2,t
delete_by d2,t
through d2,t
through_delete d2,t
chain d2,t
chain_one d2,t
sole d
chain_sole d
through_find d true t
rewhere d2
rewhere_all d2
update_all d2,t,zz
merge t
or d2,t
unscope 1
relation_build ["Depot", nil]
relations d,t
one_relation d2
rewhere_rel d2
rewhere_yard d2
only_find d
"##;

pub const MERGES_SCRIPT: &str = "MergeProbe.run\nputs \"probe passed\"\n";

/// The type and the key are a condition each: what `merge`, `rewhere` and `unscope` replace or take out, and a range.
pub const MERGES_EXPECTED: &str = r##"merge d2
merge_type d2
merge_key d2
merge_column d2
merge_into d
rewhere_key t
rewhere_record d
unscope_key d,d2,t
unscope_one d,d2
unscope_type d,t
unscope_both d,d2,t
range d,d2,t
range_list d,t
endless d2
mixed_merge d
mixed_into t
mixed_unscope d,t
mixed_rewhere d2
range_build nil
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "app/models/application_record.rb",
            r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##,
        )
        .write(
            "app/models/vehicle.rb",
            r##"class Vehicle < ApplicationRecord
  has_many :inspections, as: :subject
end
"##,
        )
        .write(
            "app/models/truck.rb",
            r##"class Truck < Vehicle
end
"##,
        )
        .write(
            "app/models/depot.rb",
            r##"class Depot < ApplicationRecord
  has_many :inspections, as: :subject
end
"##,
        )
        .write(
            "app/models/inspection.rb",
            r##"class Inspection < ApplicationRecord
  belongs_to :subject, polymorphic: true, optional: true
  belongs_to :yard, optional: true
  scope :about, ->(thing) { where(subject: thing) }
end
"##,
        )
        .write(
            "app/models/audit.rb",
            r##"class Audit < Inspection
end
"##,
        )
        .write(
            "app/models/yard.rb",
            r##"class Yard < ApplicationRecord
  has_many :inspections
  has_many :depots
end
"##,
        )
        .write(
            "app/models/finder_probe.rb",
            r##"class FinderProbe
  def self.left
    Inspection.order(:result).pluck(:result).join(",")
  end

  def self.fill(t, d, d2, y)
    Inspection.delete_all
    Inspection.create!(result: "t", subject: t, yard_id: y.id)
    Inspection.create!(result: "d", subject: d, yard_id: y.id)
    Inspection.create!(result: "d2", subject: d2)
  end

  def self.run
    t = Truck.create!(plate: "T1")
    d = Depot.create!(name: "D1")
    d2 = Depot.create!(name: "D2")
    y = Yard.create!(name: "Y")
    fill(t, d, d2, y)
    Inspection.destroy_by(subject: [d])
    puts "destroy_by #{left}"
    fill(t, d, d2, y)
    Inspection.delete_by(subject: Depot.where(name: "D1"))
    puts "delete_by #{left}"
    fill(t, d, d2, y)
    y.inspections.destroy_by(subject: [d])
    puts "through #{left}"
    fill(t, d, d2, y)
    y.inspections.delete_by(subject: [d])
    puts "through_delete #{left}"
    fill(t, d, d2, y)
    Inspection.where(yard_id: y.id).destroy_by(subject: [d])
    puts "chain #{left}"
    fill(t, d, d2, y)
    Inspection.where(yard_id: y.id).delete_by(subject: d)
    puts "chain_one #{left}"
    fill(t, d, d2, y)
    puts "sole #{Inspection.find_sole_by(subject: [d]).result}"
    puts "chain_sole #{Inspection.where(yard_id: y.id).find_sole_by(subject: [d]).result}"
    puts "through_find #{y.inspections.find_by(subject: [d])&.result} #{y.inspections.exists?(subject: [t])} #{y.inspections.find_by!(subject: [t]).result}"
    puts "rewhere #{Inspection.where(subject: [t]).rewhere(subject: [d2]).pluck(:result).join(",")}"
    puts "rewhere_all #{Inspection.where(subject: [t, d]).rewhere(subject: d2).pluck(:result).join(",")}"
    Inspection.where(subject: [d]).update_all(result: "zz")
    puts "update_all #{left}"
    puts "merge #{Inspection.where(yard_id: y.id).merge(Inspection.where(subject: [t])).pluck(:result).join(",")}"
    puts "or #{Inspection.where(subject: [t]).or(Inspection.where(subject: [d2])).order(:result).pluck(:result).join(",")}"
    puts "unscope #{Inspection.where(subject: [t]).unscope(where: :subject).count}"
    puts "relation_build #{Inspection.where(subject: Depot.where(name: "D1")).build({}).then { |b| [b.subject_type, b.subject_id] }.inspect}"
    fill(t, d, d2, y)
    puts "relations #{Inspection.where(subject: [Depot.where(name: "D1"), t]).order(:result).pluck(:result).join(",")}"
    puts "one_relation #{Inspection.where(subject: [Depot.where(name: "D2")]).pluck(:result).join(",")}"
    puts "rewhere_rel #{Inspection.where(subject: [t, d]).rewhere(subject: Depot.where(name: "D2")).pluck(:result).join(",")}"
    puts "rewhere_yard #{Inspection.where(yard: y).rewhere(yard: nil).pluck(:result).join(",")}"
    puts "only_find #{only(d)}"
  end

  def self.only(thing)
    Inspection.find_by!(subject: thing).result
  end
end
"##,
        )
        .write(
            "app/models/merge_probe.rb",
            r##"class MergeProbe
  def self.names(rel)
    rel.order(:result).pluck(:result).join(",")
  end

  def self.show(label)
    puts "#{label} #{yield}"
  rescue StandardError => e
    puts "#{label} raised #{e.class}"
  end

  def self.run
    t = Truck.create!(plate: "T1")
    d = Depot.create!(name: "D1")
    d2 = Depot.create!(name: "D2")
    Inspection.create!(result: "t", subject: t)
    Inspection.create!(result: "d", subject: d)
    Inspection.create!(result: "d2", subject: d2)
    show("merge") { names(Inspection.where(subject: [d]).merge(Inspection.where(subject: [d2]))) }
    show("merge_type") { names(Inspection.where(subject: [t]).merge(Inspection.where(subject: [d2]))) }
    show("merge_key") { names(Inspection.where(subject: [d]).merge(Inspection.where(subject: [2]))) }
    show("merge_column") { names(Inspection.where(subject: [d]).merge(Inspection.where(subject_id: 2))) }
    show("merge_into") { names(Inspection.where(subject_type: "Vehicle").merge(Inspection.where(subject: [d]))) }
    show("rewhere_key") { names(Inspection.where(subject_type: "Vehicle").rewhere(subject: [1])) }
    show("rewhere_record") { names(Inspection.where(subject_type: "Vehicle").rewhere(subject: [d])) }
    show("unscope_key") { names(Inspection.where(subject: [1]).unscope(where: :subject_id)) }
    show("unscope_one") { names(Inspection.where(subject: [d]).unscope(where: :subject_id)) }
    show("unscope_type") { names(Inspection.where(subject: [d]).unscope(where: :subject_type)) }
    show("unscope_both") { names(Inspection.where(subject: [d]).unscope(where: [:subject_type, :subject_id])) }
    range = (1..2)
    show("range") { names(Inspection.where(subject: range)) }
    show("range_list") { names(Inspection.where(subject: [1..1])) }
    open = (2..)
    show("endless") { names(Inspection.where(subject: open)) }
    show("mixed_merge") { names(Inspection.where(subject_type: "Depot").merge(Inspection.where(subject: [d, t]))) }
    show("mixed_into") { names(Inspection.where(subject: [d, t]).merge(Inspection.where(subject_type: "Vehicle"))) }
    show("mixed_unscope") { names(Inspection.where(subject: [d, t]).unscope(where: :subject_type)) }
    show("mixed_rewhere") { names(Inspection.where(subject: [d, t]).rewhere(subject: d2)) }
    show("range_build") { Inspection.where(subject: [1..3]).build({}).subject_id.inspect }
  end
end
"##,
        )
        .write(
            "app/models/key_probe.rb",
            r##"class Counted
  def initialize(thing)
    @thing = thing
    @asked = 0
  end

  attr_reader :asked

  def thing
    @asked += 1
    @thing
  end

  def find
    Inspection.find_by(subject: thing)&.result
  end
end

class KeyProbe
  def self.names(rel)
    rel.order(:result).pluck(:result).join(",")
  end

  def self.show(label)
    puts "#{label} #{yield}"
  rescue StandardError => e
    puts "#{label} raised #{e.class}"
  end

  def self.run
    t = Truck.create!(plate: "T1")
    d = Depot.create!(name: "D1")
    d2 = Depot.create!(name: "D2")
    Inspection.create!(result: "t", subject: t)
    Inspection.create!(result: "d", subject: d)
    Inspection.create!(result: "d2", subject: d2)
    Inspection.create!(result: "n")
    show("int") { names(Inspection.where(subject: 1)) }
    show("text") { names(Inspection.where(subject: "1")) }
    id = d.id
    show("local") { names(Inspection.where(subject: id)) }
    show("ints") { names(Inspection.where(subject: [1])) }
    show("two") { names(Inspection.where(subject: [1, 2])) }
    show("not_ints") { names(Inspection.where.not(subject: [1])) }
    show("not_int") { names(Inspection.where.not(subject: 1)) }
    show("mixed") { names(Inspection.where(subject: [d, 2])) }
    show("nils") { names(Inspection.where(subject: [nil])) }
    show("not_nils") { names(Inspection.where.not(subject: [nil])) }
    show("nil_build") { b = Inspection.where(subject_id: 1).where(subject: Counted.new(nil).thing).build({}); "#{b.subject_id.inspect} #{b.subject_type.inspect}" }
    show("one_build") { b = Inspection.where(subject: [d]).build({}); "#{b.subject_id == d.id} #{b.subject_type.inspect}" }
    show("many_build") { b = Inspection.where(subject: [d, d2]).build({}); "#{b.subject_id.inspect} #{b.subject_type.inspect}" }
    show("called_build") { b = Inspection.where(subject: Counted.new(d).thing).build({}); "#{b.subject_id == d.id} #{b.subject_type.inspect}" }
    show("empty_or_plain") { names(Inspection.where(subject: []).or(Inspection.where(result: "d"))) }
    show("empty_count") { Inspection.where(subject: []).count }
    h = Counted.new(d)
    show("asked") { "#{h.find} #{h.asked}" }
    show("typed_find") { Inspection.find_by(subject: d, subject_type: "Vehicle").inspect }
    show("typed_find_same") { Inspection.find_by(subject: d, subject_type: "Depot")&.result }
    show("typed_where") { names(Inspection.where(subject: d, subject_type: "Vehicle")) }
    show("typed_list") { names(Inspection.where(subject: [d, t], subject_type: "Vehicle")) }
    show("typed_first") { names(Inspection.where(subject_type: "Vehicle", subject: d)) }
    show("bool") { names(Inspection.where(subject: false)) }
  end
end
"##,
        )
        .write(
            "app/models/probe.rb",
            r##"class Holder
  def initialize(thing)
    @thing = thing
  end

  attr_reader :thing
end

class Probe
  def self.names(rel)
    rel.order(:result).pluck(:result).join(",")
  end

  def self.run
    y = Yard.create!(name: "Y")
    t = Truck.create!(plate: "T1")
    v = Vehicle.create!(plate: "V1")
    d = Depot.create!(name: "D1", yard_id: y.id)
    d2 = Depot.create!(name: "D2")
    Inspection.create!(result: "t", subject: t, yard_id: y.id)
    Inspection.create!(result: "v", subject: v)
    Inspection.create!(result: "d", subject: d, yard_id: y.id)
    Inspection.create!(result: "d2", subject: d2)
    Inspection.create!(result: "n")
    puts "list #{names(Inspection.where(subject: [t, d]))}"
    list = [d, d2]
    puts "var #{names(Inspection.where(subject: list))}"
    puts "empty #{names(Inspection.where(subject: []))}"
    puts "compact #{names(Inspection.where(subject: [d, nil].compact))}"
    puts "with_nil #{names(Inspection.where(subject: [d, nil]))}"
    puts "relation #{names(Inspection.where(subject: Depot.where(name: "D1")))}"
    puts "assoc #{names(Inspection.where(subject: y.depots))}"
    puts "all #{names(Inspection.where(subject: Vehicle.all))}"
    puts "called #{names(Inspection.where(subject: Holder.new(d).thing))}"
    puts "called_nil #{names(Inspection.where(subject: Holder.new(nil).thing))}"
    puts "scope #{names(Inspection.about(d))} #{names(Inspection.about([t, d2]))} #{names(Inspection.about(Depot.all))} #{names(Inspection.about(nil))}"
    puts "through #{names(y.inspections.where(subject: y.depots))}"
    puts "two #{names(Inspection.where(subject: [t, d], yard: y))}"
    puts "not #{names(Inspection.where.not(subject: [t, d]))}"
    puts "not_rel #{names(Inspection.where.not(subject: Depot.all))}"
    puts "find_by #{Inspection.find_by(subject: Holder.new(d2).thing)&.result}"
    puts "finders #{Inspection.find_by(subject: d)&.result} #{Inspection.find_by!(subject: t).result} #{Inspection.find_by(subject: d, result: "t").inspect}"
    puts "kinds #{Audit.create!(result: "au", subject: d).result} #{Audit.find_by(subject: d)&.result} #{Audit.find_by(subject: t).inspect} #{Audit.where(subject: [d, t]).count}"
    Audit.delete_all
    puts "exists #{Inspection.exists?(subject: [d2])} #{Inspection.exists?(subject: [])}"
    puts "count #{Inspection.where(subject: [d, d2]).count}"
    built = Inspection.where(subject: Holder.new(t).thing).new
    puts "built #{built.subject_type} #{built.subject_id == t.id}"
    y.inspections.where(subject: y.depots.where(name: "D1")).destroy_all
    puts "destroyed #{names(Inspection.all)}"
  end
end
"##,
        )
        .write(
            "db/schema.rb",
            r##"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "vehicles", force: :cascade do |t|
    t.string "type"
    t.string "plate"
  end
  create_table "depots", force: :cascade do |t|
    t.string "name"
    t.integer "yard_id"
  end
  create_table "yards", force: :cascade do |t|
    t.string "name"
  end
  create_table "inspections", force: :cascade do |t|
    t.string "type"
    t.string "result"
    t.string "subject_type"
    t.integer "subject_id"
    t.integer "yard_id"
  end
end
"##,
        )
}
