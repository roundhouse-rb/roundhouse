//! Regression tests for CRuby runtime & emitted-model performance optimizations:
//! 1. Rails::MemoryStore zero-copy deeply-immutable `Data` (`ImmutableBox`) and
//!    immutable-subtree `Data` (`CopyBox` sharing frozen subtrees), while keeping
//!    mutable `Data` without frozen subtrees, ivar-bearing `Data`, and custom-ctor
//!    / custom-deconstruct `Data` on Marshal.
//! 2. ActiveRecord::Base#==, #eql?, #hash, #changed?, #changes_to_save, and
//!    #attribute_changed? scalar fast paths on both CoW (`@__rh_raw_row == true`)
//!    and lazy-dirty (`@__rh_raw_row` Array) records (avoiding JSON baseline
//!    decoding when inspecting unrelated scalar attributes).
//! 3. ActiveSupport::TimeZone#parse canonical ASCII ISO-8601 / SQL timestamp
//!    fast path (UTC, fixed-offset, DST gap/fold, fractional subseconds, offsets,
//!    and non-canonical fallback to `Date._parse`).
//! 4. ParamBuilder empty query-string and plain-component decode fast paths.
//! 5. Preloaded `has_many` accessor binding the cache ivar once instead of
//!    invoking the lazy cache getter four times per read.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :projects do |t|
    t.string :name, null: false
  end
  create_table :items do |t|
    t.integer :project_id, null: false
    t.string :title, null: false
    t.integer :priority, null: false, default: 0
    t.boolean :flagged, null: false, default: false
    t.float :weight
    t.json :payload
  end
  create_table :lazy_items do |t|
    t.integer :owner_id
    t.string :label, null: false
    t.boolean :active, null: false, default: true
    t.json :blob_a
    t.json :blob_b
  end
  create_table :override_items do |t|
    t.integer :priority, null: false, default: 0
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const PROJECT_MODEL: &str = r#"class Project < ApplicationRecord
  has_many :items
end
"#;

const ITEM_MODEL: &str = r#"class Item < ApplicationRecord
  belongs_to :project
end
"#;

const LAZY_ITEM_MODEL: &str = r#"class LazyItem < ApplicationRecord
  def direct_overwrite_label(val)
    @label = val
  end
end
"#;

const OVERRIDE_ITEM_MODEL: &str = "class OverrideItem < ApplicationRecord\nend\n";

#[test]
fn cruby_perf_memory_store_data_dirty_tz_param_builder_and_has_many() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/project.rb", PROJECT_MODEL)
        .write("app/models/item.rb", ITEM_MODEL)
        .write("app/models/lazy_item.rb", LAZY_ITEM_MODEL)
        .write("app/models/override_item.rb", OVERRIDE_ITEM_MODEL)
        .write(
            "test/models/perf_memory_store_dirty_tz_test.rb",
            r##"require "test_helper"

class PerfMemoryStoreDirtyTzTest < ActiveSupport::TestCase
  FrozenLeaf = Data.define(:id, :tag, :at)
  MixedBundle = Data.define(:leaves, :dates, :totals)
  MutableOnly = Data.define(:label, :list)
  ShadowReflectionData = Data.define(:class, :instance_variables, :singleton_methods, :is_a?)
  AllocatableData = Data.define(:value)
  AliasAllocNewData = Data.define(:leaves, :dates)
  UndefNewData = Data.define(:leaves, :dates)
  UndefDeconstructData = Data.define(:value)
  PostWriteSabotageData = Data.define(:shared, :mutable)
  SharedLeafData = Data.define(:shared, :copies)
  CustomDeconstruct = Data.define(:a, :b) do
    def deconstruct
      [a]
    end
  end
  CustomInit = Data.define(:leaves, :dates) do
    def initialize(leaves:, dates:)
      super(leaves: leaves, dates: dates)
    end
  end
  CustomNew = Data.define(:leaves, :dates)

  test "MemoryStore zero-copies deeply-immutable Data and shares frozen subtrees in mixed Data while keeping mutable Data on Marshal" do
    store = Rails::MemoryStore.new
    dumps = 0
    loads = 0
    orig_dump = Marshal.method(:dump)
    orig_load = Marshal.method(:load)
    Marshal.define_singleton_method(:dump) do |*a|
      dumps += 1
      orig_dump.call(*a)
    end
    Marshal.define_singleton_method(:load) do |*a|
      loads += 1
      orig_load.call(*a)
    end
    begin
      # 1. Deeply-immutable Data (including frozen stdlib Date) -> ImmutableBox (zero Marshal, zero copy)
      leaf = FrozenLeaf.new(id: 7, tag: "alpha".freeze, at: Time.utc(2026, 6, 1, 12, 0, 0).freeze)
      store.write("imm_data", leaf)
      hit = store.read("imm_data")
      assert hit.equal?(leaf), "expected zero-copy ImmutableBox hit for deeply-immutable Data"
      date_bundle = MixedBundle.new(
        leaves: [leaf].freeze,
        dates: [Date.new(2026, 6, 1).freeze, Date.new(2026, 6, 2).freeze].freeze,
        totals: { "ok".freeze => 42 }.freeze
      )
      store.write("imm_date_data", date_bundle)
      assert store.read("imm_date_data").equal?(date_bundle), "expected frozen Date-bearing Data to be deeply immutable zero-copy"
      assert_equal 0, dumps
      assert_equal 0, loads

      # 2. Mixed Data with frozen container subtrees + mutable Date array -> CopyBox sharing frozen subtrees
      frozen_leaves = [leaf, FrozenLeaf.new(id: 8, tag: "beta".freeze, at: Time.utc(2026, 6, 2, 12, 0, 0).freeze)]
      frozen_leaves.concat(Array.new(10) { |i| FrozenLeaf.new(id: i, tag: "t#{i}".freeze, at: Time.utc(2026, 6, 3).freeze) }).freeze
      frozen_strings = Array.new(16) { |i| "s#{i}".freeze }.freeze
      frozen_totals = { "ok".freeze => 42 }.freeze
      dates = [Date.new(2026, 6, 1), Date.new(2026, 6, 2)].freeze
      bundle = MixedBundle.new(leaves: frozen_leaves, dates: dates, totals: frozen_totals)
      store.write("mixed_data", bundle)
      b1 = store.read("mixed_data")
      b2 = store.read("mixed_data")
      assert_instance_of MixedBundle, b1
      assert b1.leaves.equal?(frozen_leaves), "expected deeply-immutable Data subtree shared zero-copy"
      assert b2.leaves.equal?(frozen_leaves)
      assert b1.totals.equal?(frozen_totals)
      assert_equal [Date.new(2026, 6, 1), Date.new(2026, 6, 2)], b1.dates
      assert b1.dates.frozen?
      refute b1.dates[0].equal?(dates[0]), "expected unfrozen Date elements copied on read"
      assert_equal 0, dumps
      assert_equal 0, loads

      # 3. Mutable Data without frozen container subtrees stays on Marshal
      mut = MutableOnly.new(label: +"plain", list: [1, 2])
      store.write("mut_data", mut)
      assert_equal 1, dumps
      mut.list << 3
      mhit = store.read("mut_data")
      assert_equal 1, loads
      assert_equal [1, 2], mhit.list

      # 4. Data with custom deconstruct / custom initialize / custom self.new (with mutable fields) stays on Marshal
      cd = CustomDeconstruct.new(a: 1, b: 2)
      store.write("custom_decon", cd)
      assert_equal 2, dumps
      assert_equal 2, store.read("custom_decon").b

      ci = CustomInit.new(leaves: frozen_leaves, dates: dates)
      store.write("custom_init", ci)
      assert_equal 3, dumps
      assert_equal 12, store.read("custom_init").leaves.length

      mod_new = Module.new
      mod_new.define_method(:new) { |leaves, dates| super(leaves, dates) }
      CustomNew.singleton_class.prepend(mod_new)
      cn = CustomNew.new(frozen_leaves, dates)
      store.write("custom_new", cn)
      assert_equal 4, dumps, "expected CustomNew to fall back to Marshal"
      assert_equal 12, store.read("custom_new").leaves.length

      # 5. Data with member names shadowing Kernel reflection methods works safely without raising
      shadow_imm = ShadowReflectionData.new(7, 8, 9, 10)
      store.write("shadow_imm", shadow_imm)
      assert store.read("shadow_imm").equal?(shadow_imm)
      assert_equal 4, dumps

      shadow_mixed = ShadowReflectionData.new(frozen_leaves, dates, 9, 10)
      store.write("shadow_mixed", shadow_mixed)
      sm_hit = store.read("shadow_mixed")
      assert sm_hit.public_send(:class).equal?(frozen_leaves)
      assert_equal 4, dumps

      # 6. Unfrozen allocated Data (not yet initialized) stays on Marshal and keeps isolation
      unfrozen_data = AllocatableData.allocate
      store.write("unfrozen_alloc", [unfrozen_data])
      assert_equal 5, dumps, "expected unfrozen Data.allocate to fall back to Marshal"
      unfrozen_data.send(:initialize, value: "mutated")
      assert_nil store.read("unfrozen_alloc")[0].value

      # 7. Data with aliased/undefined native `new` falls back to Marshal without raising
      AliasAllocNewData.singleton_class.alias_method(:new, :allocate)
      aliased = AliasAllocNewData[frozen_leaves, dates]
      store.write("alias_alloc_new", aliased)
      assert_equal 6, dumps, "expected alias new allocate Data to fall back to Marshal"
      assert_equal 12, store.read("alias_alloc_new").leaves.length

      UndefNewData.singleton_class.undef_method(:new)
      undefed = UndefNewData[frozen_leaves, dates]
      store.write("undef_new", undefed)
      assert_equal 7, dumps, "expected undef new Data to fall back to Marshal"
      assert_equal 12, store.read("undef_new").leaves.length

      # 8. Mutable Data with only a small frozen Array stays on Marshal
      empty_imm = MutableOnly.new(label: ["a".freeze, "b".freeze].freeze, list: [1, 2])
      store.write("empty_imm_mut", empty_imm)
      assert_equal 8, dumps, "expected a small frozen container not to trigger CopyBox for mutable Data"
      assert_equal [1, 2], store.read("empty_imm_mut").list

      # 9. Shared large leaf String referenced 40x inside Data is counted once in byte budget
      big_str = "x" * 1_048_576
      shared_pkt = SharedLeafData.new(frozen_strings, Array.new(40, big_str))
      assert store.write("shared_leaf_data", shared_pkt), "expected shared 1 MiB String x40 to fit in default 32 MiB store"
      assert_equal 8, dumps
      shared_hit = store.read("shared_leaf_data")
      assert_equal 40, shared_hit.copies.length
      assert shared_hit.copies[0].equal?(shared_hit.copies[39]), "expected shared leaf identity preserved on CopyBox decode"
      refute shared_hit.copies[0].equal?(big_str), "expected mutable shared String copied on decode"

      # 10. Post-write constructor/initialize redefinition does not break CopyBox Data decode
      sab = PostWriteSabotageData.new(frozen_strings, [2])
      assert store.write("post_write_sabotage", sab)
      assert_equal 8, dumps
      PostWriteSabotageData.define_singleton_method(:new) { |*| raise "sabotaged new" }
      PostWriteSabotageData.define_singleton_method(:allocate) { raise "sabotaged allocate" }
      PostWriteSabotageData.define_method(:initialize) { |*| raise "sabotaged initialize" }
      sab_hit = store.read("post_write_sabotage")
      assert_equal frozen_strings, sab_hit.shared
      assert_equal [2], sab_hit.mutable
      assert sab_hit.frozen?

      # 11. Data with undefined `deconstruct` falls back cleanly to Marshal without raising
      UndefDeconstructData.undef_method(:deconstruct)
      ud = UndefDeconstructData.new(+"snapshot")
      assert store.write("undef_deconstruct", ud)
      assert_equal 9, dumps, "expected undef_method :deconstruct Data to fall back to Marshal"
      ud.value << "!"
      assert_equal "snapshot", store.read("undef_deconstruct").value
    ensure
      Marshal.define_singleton_method(:dump, orig_dump)
      Marshal.define_singleton_method(:load, orig_load)
    end
  end

  test "ActiveRecord::Base equality, hash, and CoW/lazy-dirty scalar attribute_changed? skip JSON decoding" do
    proj = Project.create!(name: "Alpha")
    item = Item.create!(project: proj, title: "First", priority: 3, flagged: false, weight: 1.5, payload: { "k" => "v" })

    # Equality and hash fast paths
    a = Item.find(item.id)
    b = Item.find(item.id)
    other = Item.create!(project: proj, title: "Second")
    new1 = Item.new(title: "Unsaved1")
    new2 = Item.new(title: "Unsaved2")
    new_with_id = Item.new(id: item.id)

    assert_equal a, a
    assert_equal a, b
    assert a.eql?(b)
    assert_equal a.hash, b.hash
    assert_equal 1, [a, b].uniq.size
    refute_equal a, other
    refute_equal new1, new2
    assert_equal a, new_with_id
    assert_equal a.hash, new_with_id.hash

    # Clean CoW record without JSON columns: changed?, changes_to_save, and attribute_changed? keep @__rh_raw_row == true
    loaded_proj = Project.find(proj.id)
    assert_equal true, loaded_proj.instance_variable_get(:@__rh_raw_row)
    refute loaded_proj.changed?
    assert_equal({}, loaded_proj.changes_to_save)
    assert_equal true, loaded_proj.instance_variable_get(:@__rh_raw_row)
    assert_nil loaded_proj.instance_variable_get(:@__last_saved_attributes)

    # Clean CoW record with JSON column: scalar attribute_changed? keeps @__rh_raw_row == true without decoding JSON
    assert_equal true, a.instance_variable_get(:@__rh_raw_row)
    refute a.priority_changed?
    refute a.flagged_changed?
    assert_equal true, a.instance_variable_get(:@__rh_raw_row)
    assert_nil a.instance_variable_get(:@__last_saved_attributes)
    refute a.changed?
    assert_equal({}, a.changes_to_save)

    a.priority = 9
    assert a.priority_changed?
    assert a.will_save_change_to_priority?
    assert a.changed?
    refute a.flagged_changed?
    a.priority = 3
    refute a.priority_changed?
    refute a.changed?
    a.priority_will_change!
    assert a.priority_changed?

    # Lazy-dirty non-CoW record with JSON columns: scalar attribute_changed? avoids JSON.parse / _dirty_baseline
    li = LazyItem.create!(owner_id: 42, label: "L1", active: true, blob_a: { "x" => [1, 2, 3] }, blob_b: { "y" => "z" })
    refute LazyItem._rh_cow_lazy_dirty?
    loaded = LazyItem.find(li.id)
    assert_instance_of Array, loaded.instance_variable_get(:@__rh_raw_row)
    assert_nil loaded.instance_variable_get(:@__last_saved_attributes)

    json_loads = 0
    orig_json_load = RoundhouseJsonColumn.method(:load)
    RoundhouseJsonColumn.define_singleton_method(:load) do |*args|
      json_loads += 1
      orig_json_load.call(*args)
    end
    begin
      refute loaded.owner_id_changed?
      refute loaded.active_changed?
      assert_equal 0, json_loads, "expected scalar attribute_changed? on lazy-dirty record not to parse JSON columns"
      assert_nil loaded.instance_variable_get(:@__last_saved_attributes)

      loaded.owner_id = 99
      assert loaded.owner_id_changed?
      assert_equal 0, json_loads
      loaded.owner_id = 42
      refute loaded.owner_id_changed?
      assert_equal 0, json_loads

      loaded.owner_id_will_change!
      assert loaded.owner_id_changed?
      assert_equal 0, json_loads
    ensure
      RoundhouseJsonColumn.define_singleton_method(:load, orig_json_load)
    end

    # Per-record singleton/extended `attributes` override is respected by scalar attribute_changed?
    sing_item = Item.create!(project: proj, title: "Sing", priority: 3, flagged: false)
    refute sing_item.priority_changed? # warms _rh_scalar_dirty_specs
    sing_item.define_singleton_method(:attributes) { super().merge("priority" => 77) }
    assert sing_item.priority_changed?, "expected singleton attributes override to bypass scalar shortcut"
    assert_equal [3, 77], sing_item.changes_to_save["priority"]

    ext_item = Item.create!(project: proj, title: "Ext", priority: 3, flagged: false)
    refute ext_item.priority_changed?
    ext_mod = Module.new
    ext_mod.define_method(:attributes) { super().merge("priority" => 88) }
    ext_item.extend(ext_mod)
    assert ext_item.priority_changed?, "expected extended attributes override to bypass scalar shortcut"
    assert_equal [3, 88], ext_item.changes_to_save["priority"]

    # Runtime `attributes` override invalidates cached scalar dirty specs
    saved_override = OverrideItem.create!(priority: 3)
    loaded_override = OverrideItem.find(saved_override.id)
    refute loaded_override.priority_changed?
    refute saved_override.priority_changed? # warms _rh_scalar_dirty_specs
    assert OverrideItem._rh_scalar_dirty_specs, "expected OverrideItem to warm scalar dirty specs"
    override_mod = Module.new
    override_mod.define_method(:attributes) { super().merge("priority" => 999) }
    saved_override.class.prepend(override_mod)
    refute OverrideItem._rh_scalar_dirty_specs, "expected runtime attributes override to invalidate scalar dirty specs"
    assert saved_override.priority_changed?, "expected runtime attributes override to be seen by attribute_changed?"
    assert_equal [3, 999], saved_override.changes_to_save["priority"]

    # Runtime `changes_to_save` override is respected by both changed? and attribute_changed?
    clean_proj = Project.find(proj.id)
    refute clean_proj.changed?
    refute clean_proj.name_changed?
    cts_active = true
    cts_mod = Module.new
    cts_mod.define_method(:changes_to_save) { cts_active ? super().merge("name" => ["Alpha", "Beta"]) : super() }
    clean_proj.class.prepend(cts_mod)
    begin
      assert clean_proj.changed?, "expected changed? to respect runtime changes_to_save override"
      assert clean_proj.name_changed?, "expected attribute_changed? to respect runtime changes_to_save override"
    ensure
      cts_active = false
    end
  end

  test "ActiveSupport::TimeZone#parse canonical ASCII fast path matches Date._parse across UTC, offsets, and DST" do
    utc = ActiveSupport::TimeZone.lookup("UTC")
    sp = ActiveSupport::TimeZone.lookup("America/Sao_Paulo")
    ny = ActiveSupport::TimeZone.lookup("America/New_York")

    t1 = utc.parse("2026-12-19 21:37:17.882404")
    assert_equal Time.utc(2026, 12, 19, 21, 37, 17, 882404), t1
    assert t1.utc?

    t2 = sp.parse("2026-12-19 18:37:17.882404")
    assert_equal -10_800, t2.utc_offset
    assert_equal 18, t2.hour
    assert_equal 882404, t2.usec

    t3 = sp.parse("2026-12-19T21:37:17.123456789Z")
    assert_equal -10_800, t3.utc_offset
    assert_equal 18, t3.hour
    assert_equal 123456789, t3.nsec

    t4 = utc.parse("2026-12-19T18:37:17-03:00")
    assert_equal Time.utc(2026, 12, 19, 21, 37, 17), t4

    t5 = utc.parse("2026-12-19T18:37:17-0300")
    assert_equal Time.utc(2026, 12, 19, 21, 37, 17), t5

    # DST spring-forward gap in America/New_York (2026-03-08 02:30 -> 03:30 EDT)
    t_gap = ny.parse("2026-03-08 02:30:00")
    assert_equal -14_400, t_gap.utc_offset
    assert_equal 3, t_gap.hour
    assert_equal 30, t_gap.min

    # DST fall-back repeated hour in America/New_York (2026-11-01 01:30 -> earlier EDT -04:00)
    t_fold = ny.parse("2026-11-01 01:30:00")
    assert_equal -14_400, t_fold.utc_offset
    assert_equal 1, t_fold.hour

    # Fractions longer than 9 digits fall back to Date._parse to preserve exact Rational subseconds
    t_subnano = utc.parse("2000-01-01T00:00:00.0000000001+00:00")
    assert_equal Rational(1, 10_000_000_000), t_subnano.subsec
    t_subnano_z = utc.parse("2000-01-01T00:00:00.0000000001Z")
    assert_equal Rational(1, 10_000_000_000), t_subnano_z.subsec

    # Non-canonical strings still fall back cleanly to Date._parse
    assert_equal 2026, utc.parse("Dec 19, 2026 10:00").year
    assert_nil utc.parse("not-a-date")
  end

  test "ParamBuilder fast paths and preloaded has_many single cache read" do
    assert_equal({}, ParamBuilder.from_query_string(""))
    assert_equal({ "page" => "2", "sort" => "recent" }, ParamBuilder.from_query_string("page=2&sort=recent"))
    assert_equal({ "q" => "hello world", "tag" => "a+b" }, ParamBuilder.from_query_string("q=hello+world&tag=a%2Bb"))
    assert_nil ParamBuilder.from_query_string("bad=%ZZ")

    proj = Project.create!(name: "Beta")
    Item.create!(project: proj, title: "I1")
    Item.create!(project: proj, title: "I2")
    loaded_proj = Project.includes(:items).find(proj.id)
    assert_equal 2, loaded_proj.items.size

    # Verify repeated reads of preloaded has_many hit the bound CollectionProxy with 1 cache read per call
    cache_calls = 0
    orig_cache = Project.instance_method(:__items_cache)
    Project.define_method(:__items_cache) do
      cache_calls += 1
      orig_cache.bind_call(self)
    end
    begin
      5.times { assert_equal 2, loaded_proj.items.size }
      assert_equal 5, cache_calls, "expected 1 __items_cache call per has_many read, not 4"
    ensure
      Project.define_method(:__items_cache, orig_cache)
    end
  end
end
"##,
        )
        .run_test("test/models/perf_memory_store_dirty_tz_test.rb");

    run.assert_passes();
}
