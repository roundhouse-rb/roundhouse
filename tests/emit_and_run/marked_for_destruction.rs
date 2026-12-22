//! `mark_for_destruction`: the owner's save destroys a marked child of an autosaving association, without
//! validating it. The answers are ActiveRecord 8.1.4.1's.

use super::emit_and_run;

const PROBE: &str = r##"module Probe
  def self.check(label, got, want)
    raise "#{label}: #{got.inspect}, Rails #{want.inspect}" unless got == want
  end

  def self.kit
    kit = Kit.create!(name: "radio")
    3.times { |i| Part.create!(kit_id: kit.id, code: "p#{i}") }
    2.times { |i| Label.create!(kit_id: kit.id, text: "l#{i}") }
    Kit.find(kit.id)
  end

  def self.run
    k = kit
    check("unmarked", k.parts.map { |part| part.marked_for_destruction? }, [false, false, false])
    k.parts.each { |part| part.mark_for_destruction if part.code == "p1" }
    k.parts.each { |part| part.code = "" if part.marked_for_destruction? }
    check("marked alone destroys nothing", Part.where(kit_id: k.id).count, 3)
    check("unmarked ones", k.parts.reject(&:marked_for_destruction?).map(&:code), ["p0", "p2"])
    check("a marked one is not validated", k.valid?, true)
    check("save", k.save, true)
    check("destroyed", Part.where(kit_id: k.id).order(:id).pluck(:code), ["p0", "p2"])
    check("gone from the collection", k.parts.map(&:code), ["p0", "p2"])

    built = k.parts.build(code: "new")
    built.mark_for_destruction
    check("save beside a built one", k.save, true)
    check("the built one is not saved", [built.new_record?, Part.where(kit_id: k.id).count, k.parts.size], [true, 2, 2])

    k = kit
    k.parts_attributes = [{ id: k.parts.first.id, _destroy: "1" }]
    check("_destroy marks", k.parts.map { |part| part.marked_for_destruction? }, [true, false, false])
    k.save!
    check("_destroy destroys once", [Part.where(kit_id: k.id).count, Part.gone.count("p0")], [2, 1])

    k = kit
    k.labels.each { |label| label.mark_for_destruction }
    k.labels.build(text: "built").mark_for_destruction
    check("no autosave", [k.save, Label.where(kit_id: k.id).count], [true, 3])

    part = Part.first
    part.mark_for_destruction
    check("reload takes the mark off", part.reload.marked_for_destruction?, false)

    k = kit
    k.create_box!(size: 3)
    k = Kit.find(k.id)
    k.box.mark_for_destruction
    k.save!
    check("has_one", [k.box.destroyed?, Box.where(kit_id: k.id).count], [true, 0])

    seal = Seal.create!(kit: kit)
    seal = Seal.find(seal.id)
    kit_id = seal.kit_id
    seal.kit.mark_for_destruction
    seal.save!
    check("belongs_to", [seal.kit_id, Kit.exists?(kit_id)], [nil, false])

    k = kit
    k.parts.first.update!(code: "keep")
    k = Kit.find(k.id)
    k.parts.each { |part| part.mark_for_destruction }
    refused = begin
      k.save
    rescue ActiveRecord::RecordNotDestroyed
      :refused
    end
    check("a child that refuses rolls the save back", [refused, Part.where(kit_id: k.id).count], [:refused, 3])

    bolt = Bolt.create!(kit: kit)
    bolt = Bolt.find(bolt.id)
    bolt.kit.mark_for_destruction
    check("a required one marked is absent", [bolt.save, bolt.errors.full_messages, Kit.exists?(bolt.kit_id)], [false, ["Kit must exist"], true])

    crate = Crate.create!(kit: kit)
    Lid.create!(crate_id: crate.id)
    crate = Crate.find(crate.id)
    kit_id = crate.kit_id
    crate.lid.mark_for_destruction
    crate.kit.mark_for_destruction
    crate.save!
    check("nested attributes autosave a singular target", [Lid.where(crate_id: crate.id).count, crate.kit_id, Kit.exists?(kit_id)], [0, nil, false])

    crate = Crate.new(kit: kit)
    crate.tag = Tag.new(text: "")
    check("an invalid target", [crate.valid?, crate.errors.full_messages], [false, ["Tag text can't be blank"]])
    crate.tag.mark_for_destruction
    check("one marked is not validated", crate.valid?, true)

    seal = Seal.new(kit: Kit.new(name: "unsaved"))
    seal.kit.mark_for_destruction
    seal.save!
    check("a new one marked is not inserted", [seal.kit_id, Kit.where(name: "unsaved").count], [nil, 0])

    crate = Crate.create!(kit: kit)
    crate = Crate.find(crate.id)
    crate.kit_attributes = { id: crate.kit_id, name: "" }
    kit_id = crate.kit_id
    crate.kit.mark_for_destruction
    check("staged changes of a marked one are not saved", [crate.save, crate.kit_id, Kit.exists?(kit_id)], [true, nil, false])

    crate = Crate.create!(kit: Kit.create!(name: "keep"))
    crate = Crate.find(crate.id)
    kit_id = crate.kit_id
    crate.kit_attributes = { id: kit_id, _destroy: "1" }
    check("a belongs_to target that refuses stops the save", [crate.save, Kit.exists?(kit_id), Kit.refused], [false, true, 1])

    crate = Crate.new
    crate.tag = Tag.new(text: "blocked")
    check("the child's own error on its owner", [crate.valid?, crate.errors.full_messages], [false, ["Tag crate is blocked"]])

    named = Named.new(child: kit, gone: [Lost.new(text: "g")])
    named.record = Record.new(text: "r")
    named.save!
    named = Named.find(named.id)
    named.record.text = ""
    named.gone.each { |lost| lost.mark_for_destruction }
    check("names a generated local has", [named.valid?, named.errors.full_messages], [false, ["Record text can't be blank"]])
    named.record.mark_for_destruction
    named.child.mark_for_destruction
    check("marked under those names", [named.save, Record.count, Lost.count, named.child_id], [true, 0, 0, nil])

    hook = Hook.find(Hook.create!(kit: kit).id)
    hook.kit_attributes = { id: hook.kit_id, name: "z" }
    hook.kit.mark_for_destruction
    check("changes waiting do not stand for a marked one", [hook.save, hook.errors.full_messages, Kit.exists?(hook.kit_id)], [false, ["Kit must exist"], true])

    crate = Crate.create!(kit: kit)
    lid = Lid.create!(crate_id: crate.id, size: 1)
    crate = Crate.find(crate.id)
    crate.lid_attributes = { id: lid.id, _destroy: "1" }
    crate.lid.reload
    check("reload keeps a has_one", [crate.save, Lid.exists?(lid.id)], [true, true])
    crate.lid_attributes = { id: lid.id, _destroy: "1" }
    crate.lid_attributes = { id: lid.id, size: 5 }
    check("a later change does not take the mark off", [crate.save, Lid.exists?(lid.id)], [true, false])

    k = kit
    k.parts_attributes = [{ id: k.parts.first.id, _destroy: "1" }]
    k.parts.to_a.first.reload
    check("reload keeps one of a has_many", [k.save, Part.where(kit_id: k.id).count], [true, 3])

    crate = Crate.create!(kit: kit)
    lid = Lid.create!(crate_id: crate.id, size: 9)
    crate = Crate.find(crate.id)
    crate.lid_attributes = { id: lid.id, _destroy: "1" }
    check("a has_one that refuses is asked once", [crate.save, Lid.refused, Lid.exists?(lid.id)], [true, 1, true])

    old = Pass.create!(student_id: 42, uses: 1)
    old.increment!(:uses, 2)
    old.decrement!(:uses)
    check("counted by the primary key", Pass.find(42).uses, 2)
  end
end
"##;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/kit.rb", "class Kit < ApplicationRecord\n  REFUSED = []\n  has_many :parts\n  has_many :labels\n  has_one :box, autosave: true\n  accepts_nested_attributes_for :parts, allow_destroy: true\n  validates :name, presence: true\n  before_destroy :refuse, if: -> { name == \"keep\" }\n\n  def refuse\n    REFUSED << id\n    throw :abort\n  end\n\n  def self.refused\n    REFUSED.size\n  end\nend\n")
        .write("app/models/part.rb", "class Part < ApplicationRecord\n  GONE = []\n  belongs_to :kit\n  validates :code, presence: true\n  before_destroy { throw :abort if code == \"keep\" }\n  after_destroy { GONE << (code_was || code) }\n\n  def self.gone\n    GONE\n  end\nend\n")
        .write("app/models/label.rb", "class Label < ApplicationRecord\n  belongs_to :kit\nend\n")
        .write("app/models/box.rb", "class Box < ApplicationRecord\n  belongs_to :kit\nend\n")
        .write("app/models/seal.rb", "class Seal < ApplicationRecord\n  belongs_to :kit, autosave: true, optional: true\nend\n")
        .write("app/models/crate.rb", "class Crate < ApplicationRecord\n  belongs_to :kit, optional: true\n  has_one :lid\n  has_one :tag, autosave: true, validate: true\n  accepts_nested_attributes_for :lid, :kit, allow_destroy: true\nend\n")
        .write("app/models/lid.rb", "class Lid < ApplicationRecord\n  REFUSED = []\n  belongs_to :crate\n  before_destroy :refuse, if: -> { size == 9 }\n\n  def refuse\n    REFUSED << id\n    throw :abort\n  end\n\n  def self.refused\n    REFUSED.size\n  end\nend\n")
        .write("app/models/tag.rb", "class Tag < ApplicationRecord\n  belongs_to :crate\n  validates :text, presence: true\n  validate { errors.add(:crate, \"is blocked\") if text == \"blocked\" }\nend\n")
        .write("app/models/bolt.rb", "class Bolt < ApplicationRecord\n  belongs_to :kit, autosave: true\nend\n")
        .write("app/models/pass.rb", "class Pass < ApplicationRecord\n  self.primary_key = \"student_id\"\nend\n")
        .write("app/models/named.rb", "class Named < ApplicationRecord\n  self.table_name = \"named\"\n  belongs_to :child, class_name: \"Kit\", autosave: true, optional: true\n  has_one :record, autosave: true, validate: true\n  has_many :gone, class_name: \"Lost\", autosave: true\nend\n")
        .write("app/models/record.rb", "class Record < ApplicationRecord\n  belongs_to :named\n  validates :text, presence: true\nend\n")
        .write("app/models/lost.rb", "class Lost < ApplicationRecord\n  self.table_name = \"lost\"\n  belongs_to :named\nend\n")
        .write("app/models/hook.rb", "class Hook < ApplicationRecord\n  belongs_to :kit\n  accepts_nested_attributes_for :kit, allow_destroy: true\nend\n")
        .write("app/models/probe.rb", PROBE)
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"named\", force: :cascade do |t|\n    t.integer \"child_id\"\n  end\n  create_table \"records\", force: :cascade do |t|\n    t.integer \"named_id\"\n    t.string \"text\"\n  end\n  create_table \"lost\", force: :cascade do |t|\n    t.integer \"named_id\"\n    t.string \"text\"\n  end\n  create_table \"crates\", force: :cascade do |t|\n    t.integer \"kit_id\"\n  end\n  create_table \"hooks\", force: :cascade do |t|\n    t.integer \"kit_id\"\n  end\n  create_table \"lids\", force: :cascade do |t|\n    t.integer \"size\"\n    t.integer \"crate_id\"\n  end\n  create_table \"tags\", force: :cascade do |t|\n    t.integer \"crate_id\"\n    t.string \"text\"\n  end\n  create_table \"bolts\", force: :cascade do |t|\n    t.integer \"kit_id\"\n  end\n  create_table \"passes\", primary_key: \"student_id\", force: :cascade do |t|\n    t.integer \"uses\"\n  end\n  create_table \"kits\", force: :cascade do |t|\n    t.string \"name\"\n  end\n  create_table \"parts\", force: :cascade do |t|\n    t.integer \"kit_id\"\n    t.string \"code\"\n  end\n  create_table \"labels\", force: :cascade do |t|\n    t.integer \"kit_id\"\n    t.string \"text\"\n  end\n  create_table \"boxes\", force: :cascade do |t|\n    t.integer \"kit_id\"\n    t.integer \"size\"\n  end\n  create_table \"seals\", force: :cascade do |t|\n    t.integer \"kit_id\"\n  end\nend\n",
        )
}

const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

#[test]
fn an_owner_destroys_the_children_marked() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_owner_destroys_the_children_marked_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
fn a_strict_target_reports_the_mark() {
    let (_, errors) = app().emit(roundhouse::project::BuildTarget::Rust);
    assert!(errors.iter().any(|e| e.contains("ActiveRecord::Base#mark_for_destruction")), "{errors:#?}");
}
