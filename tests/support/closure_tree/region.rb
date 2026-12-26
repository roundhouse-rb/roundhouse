class Region < ApplicationRecord
  has_closure_tree order: "name"
  validates :name, presence: true

  # The app's own, over the gem's.
  def level = "level #{depth}"

  def self.names(rows) = rows.map(&:name)
  def self.table = RegionHierarchy.all.map { |row| [row.ancestor_id, row.descendant_id, row.generations] }.sort

  def told
    [
      "#{name} #{root?} #{child?} #{leaf?} #{depth} #{level} #{root.name}",
      Region.names(children), Region.names(self_and_ancestors), Region.names(ancestors), Region.names(self_and_descendants),
      Region.names(descendants), Region.names(siblings), Region.names(leaves), ancestry_path
    ].map(&:to_s).join(" | ")
  end

  def ids = [ancestor_ids, self_and_ancestors_ids, descendant_ids, self_and_descendant_ids, sibling_ids, child_ids]
  def kin(other) = [parent_of?(other), child_of?(other), ancestor_of?(other), descendant_of?(other), family_of?(other), root_of?(other)]

  def self.asked
    out = []
    top = create!(name: "top")
    b = create!(name: "b", parent: top)
    a = create!(name: "a", parent_id: top.id)
    c = create!(name: "c", parent: b)
    d = c.children.create!(name: "d")
    alone = create!(name: "alone")
    out << table.to_s
    [top, a, b, c, d, alone].each { |node| out << node.told << node.ids.to_s }
    out << [names(roots), names(leaves), root.name].to_s
    out << [b.kin(c), c.kin(b), top.kin(d), d.kin(top), a.kin(alone)].to_s
    c.update!(parent: a)
    out << table.to_s << [names(find(d.id).self_and_ancestors), d.depth, names(c.ancestors), c.depth].to_s
    top.parent = d
    out << [top.valid?, top.errors.full_messages, top.save].to_s
    b.add_child(alone)
    out << [alone.parent_id == b.id, alone.depth, names(find(alone.id).ancestors)].to_s
    c.update!(parent: nil)
    out << [c.root?, c.depth, table].to_s
    a.destroy
    b.destroy
    out << table.to_s << order(:id).map { |node| [node.name, node.parent_id] }.to_s
    RegionHierarchy.delete_all
    rebuild!
    out << table.to_s
    fresh = new(name: "f")
    out << [fresh.root?, fresh.leaf?, fresh.depth, names(fresh.self_and_ancestors)].to_s
    out
  end
end
