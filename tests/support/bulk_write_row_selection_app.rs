//! Which rows `delete_all` and `update_all` write for a relation carrying `group`/`having`, `distinct` or a CTE, set
//! directly or by `merge`, as Rails 8.1.4: grouped keys go through a subselect, and `delete_all` refuses `distinct` and
//! `with` before it runs any SQL. Every one of them wrote all the rows the WHERE matched (#572).

use super::emit_and_run;

pub const SCHEMA: &str = "ActiveRecord::Schema.define do\ncreate_table(:keepers) { |t| t.string :label }\ncreate_table(:entries) { |t| t.string :name; t.integer :keeper_id; t.string :flag }\nend\n";

pub const KEEPER: &str = r##"class Keeper < ActiveRecord::Base
  has_many :entries

  def delete_named
    entries.group(:name).having("name = 'b'").delete_all
  end

  def update_named
    entries.group(:name).having("name = 'b'").update_all(flag: "u")
  end

  def delete_distinct
    entries.merge(Entry.distinct).delete_all
  end

  def update_distinct
    entries.merge(Entry.distinct).update_all(flag: "u")
  end
end
"##;

pub const ENTRY: &str = r##"class Entry < ActiveRecord::Base
  belongs_to :keeper, optional: true
  scope :everything, -> { where("1=1") }
  scope :crowded, -> { group(:keeper_id).having("COUNT(*) > 2") }
end
"##;

pub const PROBE: &str = r##"class BulkProbe
  def self.delete_group_having_no_rows
    Entry.group(:keeper_id).having("COUNT(*) > 5").delete_all
  end

  def self.update_group_having_no_rows
    Entry.group(:keeper_id).having("COUNT(*) > 5").update_all(flag: "u")
  end

  def self.delete_group_having
    Entry.group(:keeper_id).having("COUNT(*) > 2").delete_all
  end

  def self.update_group_having
    Entry.group(:keeper_id).having("COUNT(*) > 2").update_all(flag: "u")
  end

  def self.delete_group_having_where
    Entry.where("name <> 'a'").group(:keeper_id).having("COUNT(*) > 1").delete_all
  end

  def self.update_group_having_where
    Entry.where("name <> 'a'").group(:keeper_id).having("COUNT(*) > 1").update_all(flag: "u")
  end

  def self.delete_group_having_limit
    Entry.group(:keeper_id).having("COUNT(*) > 0").order("keeper_id DESC").limit(1).delete_all
  end

  def self.update_group_having_limit
    Entry.group(:keeper_id).having("COUNT(*) > 0").order("keeper_id DESC").limit(1).update_all(flag: "u")
  end

  def self.delete_group_having_joins
    Entry.joins(:keeper).group("keepers.id").having("COUNT(*) > 2").delete_all
  end

  def self.update_group_having_joins
    Entry.joins(:keeper).group("keepers.id").having("COUNT(*) > 2").update_all(flag: "u")
  end

  def self.delete_group_having_empty_in
    Entry.where(id: []).group(:keeper_id).having("COUNT(*) > 0").delete_all
  end

  def self.update_group_having_empty_in
    Entry.where(id: []).group(:keeper_id).having("COUNT(*) > 0").update_all(flag: "u")
  end

  def self.delete_group_alone
    Entry.where(name: "a").group(:keeper_id).delete_all
  end

  def self.update_group_alone
    Entry.where(name: "a").group(:keeper_id).update_all(flag: "u")
  end

  def self.delete_group_alone_limit
    Entry.group(:keeper_id).limit(5).delete_all
  end

  def self.update_group_alone_limit
    Entry.group(:keeper_id).limit(5).update_all(flag: "u")
  end

  def self.delete_group_alone_joins
    Entry.joins(:keeper).group("keepers.id").delete_all
  end

  def self.update_group_alone_joins
    Entry.joins(:keeper).group("keepers.id").update_all(flag: "u")
  end

  def self.delete_having_alone
    Entry.where(name: "a").having("COUNT(*) > 5").delete_all
  end

  def self.update_having_alone
    Entry.where(name: "a").having("COUNT(*) > 5").update_all(flag: "u")
  end

  def self.delete_scope_group_having
    Entry.everything.merge(Entry.crowded).delete_all
  end

  def self.update_scope_group_having
    Entry.everything.merge(Entry.crowded).update_all(flag: "u")
  end

  def self.delete_association_group_having
    Keeper.find(1).delete_named
  end

  def self.delete_association_merge_distinct
    Keeper.find(1).delete_distinct
  end

  def self.update_association_group_having
    Keeper.find(1).update_named
  end

  def self.update_association_merge_distinct
    Keeper.find(1).update_distinct
  end

  def self.delete_merge_having_into_group
    Entry.group(:keeper_id).merge(Entry.having("COUNT(*) > 2")).delete_all
  end

  def self.update_merge_having_into_group
    Entry.group(:keeper_id).merge(Entry.having("COUNT(*) > 2")).update_all(flag: "u")
  end

  def self.delete_distinct
    Entry.distinct.delete_all
  end

  def self.update_distinct
    Entry.distinct.update_all(flag: "u")
  end

  def self.delete_distinct_limit
    Entry.distinct.limit(1).delete_all
  end

  def self.update_distinct_limit
    Entry.distinct.limit(1).update_all(flag: "u")
  end

  def self.delete_distinct_no_rows
    Entry.where(name: "zz").distinct.delete_all
  end

  def self.update_distinct_no_rows
    Entry.where(name: "zz").distinct.update_all(flag: "u")
  end

  def self.delete_distinct_empty_in
    Entry.where(id: []).distinct.delete_all
  end

  def self.update_distinct_empty_in
    Entry.where(id: []).distinct.update_all(flag: "u")
  end

  def self.delete_distinct_none
    Entry.distinct.none.delete_all
  end

  def self.update_distinct_none
    Entry.distinct.none.update_all(flag: "u")
  end

  def self.delete_distinct_off
    Entry.distinct.distinct(false).where(name: "a").delete_all
  end

  def self.update_distinct_off
    Entry.distinct.distinct(false).where(name: "a").update_all(flag: "u")
  end

  def self.delete_merge_distinct
    Entry.everything.merge(Entry.distinct).delete_all
  end

  def self.update_merge_distinct
    Entry.everything.merge(Entry.distinct).update_all(flag: "u")
  end

  def self.delete_merge_distinct_limit
    Entry.limit(1).merge(Entry.distinct).delete_all
  end

  def self.update_merge_distinct_limit
    Entry.limit(1).merge(Entry.distinct).update_all(flag: "u")
  end

  def self.delete_recursive
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).delete_all
  end

  def self.update_recursive
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).update_all(flag: "u")
  end

  def self.delete_recursive_limit
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).limit(1).delete_all
  end

  def self.update_recursive_limit
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).limit(1).update_all(flag: "u")
  end

  def self.delete_recursive_none
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).none.delete_all
  end

  def self.update_recursive_none
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).none.update_all(flag: "u")
  end

  def self.delete_recursive_distinct
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).distinct.delete_all
  end

  def self.update_recursive_distinct
    Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")]).distinct.update_all(flag: "u")
  end

  def self.delete_merge_recursive
    Entry.everything.merge(Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")])).delete_all
  end

  def self.update_merge_recursive
    Entry.everything.merge(Entry.with_recursive(tree: [Entry.where(name: "a"), Entry.where(name: "b")])).update_all(flag: "u")
  end

  def self.delete_merge_limit
    Entry.everything.merge(Entry.limit(1)).delete_all
  end

  def self.update_merge_limit
    Entry.everything.merge(Entry.limit(1)).update_all(flag: "u")
  end

  def self.delete_merge_offset
    Entry.everything.merge(Entry.order(:id).offset(3)).delete_all
  end

  def self.update_merge_offset
    Entry.everything.merge(Entry.order(:id).offset(3)).update_all(flag: "u")
  end

  def self.delete_merge_joins
    Entry.everything.merge(Entry.joins(:keeper)).delete_all
  end

  def self.update_merge_joins
    Entry.everything.merge(Entry.joins(:keeper)).update_all(flag: "u")
  end
end
"##;

pub const SCRIPT: &str = r##"def seed_entries
  Entry.delete_all
  Keeper.delete_all
  Keeper.create!(id: 1)
  Keeper.create!(id: 2)
  [["a", 1], ["b", 1], ["c", 1], ["d", 2], ["e", 9]].each { |name, keeper| Entry.create!(name: name, keeper_id: keeper) }
end

def bulk_case(label)
  seed_entries
  answer = begin
    yield.to_s
  rescue ActiveRecord::ActiveRecordError => e
    e.message
  end
  left = Entry.order(:id).to_a.select { |entry| entry.flag.nil? }.map { |entry| entry.name }.join
  "#{label}: #{answer} [#{left}]"
end

lines = []
lines << bulk_case("delete group_having_no_rows") { BulkProbe.delete_group_having_no_rows }
lines << bulk_case("delete group_having") { BulkProbe.delete_group_having }
lines << bulk_case("delete group_having_where") { BulkProbe.delete_group_having_where }
lines << bulk_case("delete group_having_limit") { BulkProbe.delete_group_having_limit }
lines << bulk_case("delete group_having_joins") { BulkProbe.delete_group_having_joins }
lines << bulk_case("delete group_having_empty_in") { BulkProbe.delete_group_having_empty_in }
lines << bulk_case("delete group_alone") { BulkProbe.delete_group_alone }
lines << bulk_case("delete group_alone_limit") { BulkProbe.delete_group_alone_limit }
lines << bulk_case("delete group_alone_joins") { BulkProbe.delete_group_alone_joins }
lines << bulk_case("delete having_alone") { BulkProbe.delete_having_alone }
lines << bulk_case("delete scope_group_having") { BulkProbe.delete_scope_group_having }
lines << bulk_case("delete association_group_having") { BulkProbe.delete_association_group_having }
lines << bulk_case("delete association_merge_distinct") { BulkProbe.delete_association_merge_distinct }
lines << bulk_case("delete merge_having_into_group") { BulkProbe.delete_merge_having_into_group }
lines << bulk_case("delete distinct") { BulkProbe.delete_distinct }
lines << bulk_case("delete distinct_limit") { BulkProbe.delete_distinct_limit }
lines << bulk_case("delete distinct_no_rows") { BulkProbe.delete_distinct_no_rows }
lines << bulk_case("delete distinct_empty_in") { BulkProbe.delete_distinct_empty_in }
lines << bulk_case("delete distinct_none") { BulkProbe.delete_distinct_none }
lines << bulk_case("delete distinct_off") { BulkProbe.delete_distinct_off }
lines << bulk_case("delete merge_distinct") { BulkProbe.delete_merge_distinct }
lines << bulk_case("delete merge_distinct_limit") { BulkProbe.delete_merge_distinct_limit }
lines << bulk_case("delete recursive") { BulkProbe.delete_recursive }
lines << bulk_case("delete recursive_limit") { BulkProbe.delete_recursive_limit }
lines << bulk_case("delete recursive_none") { BulkProbe.delete_recursive_none }
lines << bulk_case("delete recursive_distinct") { BulkProbe.delete_recursive_distinct }
lines << bulk_case("delete merge_recursive") { BulkProbe.delete_merge_recursive }
lines << bulk_case("delete merge_limit") { BulkProbe.delete_merge_limit }
lines << bulk_case("delete merge_offset") { BulkProbe.delete_merge_offset }
lines << bulk_case("delete merge_joins") { BulkProbe.delete_merge_joins }
lines << bulk_case("update group_having_no_rows") { BulkProbe.update_group_having_no_rows }
lines << bulk_case("update group_having") { BulkProbe.update_group_having }
lines << bulk_case("update group_having_where") { BulkProbe.update_group_having_where }
lines << bulk_case("update group_having_limit") { BulkProbe.update_group_having_limit }
lines << bulk_case("update group_having_joins") { BulkProbe.update_group_having_joins }
lines << bulk_case("update group_having_empty_in") { BulkProbe.update_group_having_empty_in }
lines << bulk_case("update group_alone") { BulkProbe.update_group_alone }
lines << bulk_case("update group_alone_limit") { BulkProbe.update_group_alone_limit }
lines << bulk_case("update group_alone_joins") { BulkProbe.update_group_alone_joins }
lines << bulk_case("update having_alone") { BulkProbe.update_having_alone }
lines << bulk_case("update scope_group_having") { BulkProbe.update_scope_group_having }
lines << bulk_case("update association_group_having") { BulkProbe.update_association_group_having }
lines << bulk_case("update association_merge_distinct") { BulkProbe.update_association_merge_distinct }
lines << bulk_case("update merge_having_into_group") { BulkProbe.update_merge_having_into_group }
lines << bulk_case("update distinct") { BulkProbe.update_distinct }
lines << bulk_case("update distinct_limit") { BulkProbe.update_distinct_limit }
lines << bulk_case("update distinct_no_rows") { BulkProbe.update_distinct_no_rows }
lines << bulk_case("update distinct_empty_in") { BulkProbe.update_distinct_empty_in }
lines << bulk_case("update distinct_none") { BulkProbe.update_distinct_none }
lines << bulk_case("update distinct_off") { BulkProbe.update_distinct_off }
lines << bulk_case("update merge_distinct") { BulkProbe.update_merge_distinct }
lines << bulk_case("update merge_distinct_limit") { BulkProbe.update_merge_distinct_limit }
lines << bulk_case("update recursive") { BulkProbe.update_recursive }
lines << bulk_case("update recursive_limit") { BulkProbe.update_recursive_limit }
lines << bulk_case("update recursive_none") { BulkProbe.update_recursive_none }
lines << bulk_case("update recursive_distinct") { BulkProbe.update_recursive_distinct }
lines << bulk_case("update merge_recursive") { BulkProbe.update_merge_recursive }
lines << bulk_case("update merge_limit") { BulkProbe.update_merge_limit }
lines << bulk_case("update merge_offset") { BulkProbe.update_merge_offset }
lines << bulk_case("update merge_joins") { BulkProbe.update_merge_joins }
out = lines.join("\n")
"##;

pub const EXPECTED: &str = r##"delete group_having_no_rows: 0 [abcde]
delete group_having: 1 [bcde]
delete group_having_where: 1 [acde]
delete group_having_limit: 1 [abcd]
delete group_having_joins: 1 [bcde]
delete group_having_empty_in: 0 [abcde]
delete group_alone: 1 [bcde]
delete group_alone_limit: 3 [bc]
delete group_alone_joins: 2 [bce]
delete having_alone: 1 [bcde]
delete scope_group_having: 1 [bcde]
delete association_group_having: 1 [acde]
delete association_merge_distinct: delete_all doesn't support distinct [abcde]
delete merge_having_into_group: 1 [bcde]
delete distinct: delete_all doesn't support distinct [abcde]
delete distinct_limit: delete_all doesn't support distinct [abcde]
delete distinct_no_rows: delete_all doesn't support distinct [abcde]
delete distinct_empty_in: delete_all doesn't support distinct [abcde]
delete distinct_none: 0 [abcde]
delete distinct_off: 1 [bcde]
delete merge_distinct: delete_all doesn't support distinct [abcde]
delete merge_distinct_limit: delete_all doesn't support distinct [abcde]
delete recursive: delete_all doesn't support with [abcde]
delete recursive_limit: delete_all doesn't support with [abcde]
delete recursive_none: 0 [abcde]
delete recursive_distinct: delete_all doesn't support distinct, with [abcde]
delete merge_recursive: delete_all doesn't support with [abcde]
delete merge_limit: 1 [bcde]
delete merge_offset: 2 [abc]
delete merge_joins: 4 [e]
update group_having_no_rows: 0 [abcde]
update group_having: 1 [bcde]
update group_having_where: 1 [acde]
update group_having_limit: 1 [abcd]
update group_having_joins: 1 [bcde]
update group_having_empty_in: 0 [abcde]
update group_alone: 1 [bcde]
update group_alone_limit: 3 [bc]
update group_alone_joins: 4 [e]
update having_alone: 1 [bcde]
update scope_group_having: 1 [bcde]
update association_group_having: 1 [acde]
update association_merge_distinct: 3 [de]
update merge_having_into_group: 1 [bcde]
update distinct: 5 []
update distinct_limit: 1 [bcde]
update distinct_no_rows: 0 [abcde]
update distinct_empty_in: 0 [abcde]
update distinct_none: 0 [abcde]
update distinct_off: 1 [bcde]
update merge_distinct: 5 []
update merge_distinct_limit: 1 [bcde]
update recursive: 5 []
update recursive_limit: 1 [bcde]
update recursive_none: 0 [abcde]
update recursive_distinct: 5 []
update merge_recursive: 5 []
update merge_limit: 1 [bcde]
update merge_offset: 2 [abc]
update merge_joins: 4 [e]"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/keeper.rb", KEEPER)
        .write("app/models/entry.rb", ENTRY)
        .write("lib/bulk_probe.rb", PROBE)
}

pub fn script() -> String {
    format!("{SCRIPT}raise \"bulk writes:\\n#{{out}}\" unless out == {EXPECTED:?}\nputs \"bulk writes passed\"\n")
}
