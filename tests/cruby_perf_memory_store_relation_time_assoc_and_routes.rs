//! Regression tests for CRuby performance hotpaths:
//! 1. `Rails::MemoryStore` zero-copy frozen immutable fast-path, plain mutable
//!    graph copy isolation (no Marshal), and Marshal fallback for ActiveRecord
//!    models / custom classes, plus cached `false`/`nil` fidelity.
//! 2. Frozen schema lists & schema hashes (`schema_coded_columns`,
//!    `schema_enum_columns`, `schema_uuid_query_columns`,
//!    `schema_json_coder_columns`, `schema_column_types`,
//!    `schema_integer_query_limits`), `Model#[]`
//!    (still honoring partial-select `_missing_attribute`), inline `has_many`
//!    `CollectionProxy` fast-path (including `dup` owner isolation),
//!    `Db._current_scopes` zero-depth fast-path (`ScopeStack`), and single-pass
//!    `Relation#where` condition resolution.
//! 3. `ActiveSupport.present_db` / `present_in_zone` / `time_in_zone_of` using
//!    `WeakMap` (zero `FL_EXIVAR` ivars on `Time`) while preserving explicit
//!    non-UTC timezone across calendar arithmetic and in-place `.utc` safety.
//! 4. Per-class cached `AssociationProxy` slot resolution.
//! 5. `RouteHelpers.*_path` optional `__rh_extra = nil` on required-only routes
//!    (zero Hash allocation when omitted, kwargs & empty `**{}` parity,
//!    `ArgumentError` on stray non-Hash positional args) while keeping
//!    `**__rh_extra` on routes with optional/keyword parameters.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema.define(version: 1) do
  create_table :groups do |t|
    t.string :name, null: false
  end
  create_table :wide_items do |t|
    t.integer :group_id, null: false
    t.string :c1, null: false
    t.string :c2, null: false
    t.string :c3, null: false
    t.string :c4, null: false
    t.string :c5, null: false
    t.string :c6, null: false
    t.string :c7, null: false
    t.string :c8, null: false
    t.string :c9, null: false
    t.integer :status, null: false, default: 0
    t.datetime :occurred_at
  end
end
"#;

const ROUTES: &str = r#"Rails.application.routes.draw do
  resources :groups, only: [:index, :show]
  get "/top(/:span)", to: "groups#index", as: :top
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const GROUP_MODEL: &str = r#"class Group < ApplicationRecord
  has_many :wide_items
end
"#;

const WIDE_ITEM_MODEL: &str = r#"class WideItem < ApplicationRecord
  belongs_to :group
  enum :status, { draft: 0, live: 1 }
end
"#;

const GROUPS_CONTROLLER: &str = r##"class GroupsController < ApplicationController
  def index
    render plain: "#{groups_path}|#{group_path(1)}|#{top_path}"
  end

  def show
    render plain: group_path(params[:id])
  end
end
"##;

#[test]
fn cruby_perf_memory_store_relation_time_assoc_and_routes() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", ROUTES)
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/group.rb", GROUP_MODEL)
        .write("app/models/wide_item.rb", WIDE_ITEM_MODEL)
        .write("app/controllers/groups_controller.rb", GROUPS_CONTROLLER)
        .write(
            "test/models/perf_phase4_test.rb",
            r##"require "test_helper"

class PerfPhase4Test < ActiveSupport::TestCase
  test "Rails::MemoryStore zero-copy frozen fast-path, plain mutable copy isolation, and Marshal fallback" do
    store = Rails::MemoryStore.new

    # Deeply frozen graph returns exact object identity (zero-copy, zero Marshal.load)
    frozen_payload = {
      counts: [1, 2, 3].freeze,
      label: "cached".freeze,
      ts: Time.utc(2026, 6, 1, 12, 0, 0).freeze
    }.freeze
    marshal_loads = 0
    orig_load = Marshal.method(:load)
    Marshal.define_singleton_method(:load) do |*args|
      marshal_loads += 1
      orig_load.call(*args)
    end
    begin
      store.write("frozen_key", frozen_payload)
      hit1 = store.read("frozen_key")
      hit2 = store.fetch("frozen_key") { raise "should not recompute" }
      assert_same frozen_payload, hit1
      assert_same frozen_payload, hit2
      assert_equal 0, marshal_loads, "expected deeply frozen graph to skip Marshal.load"

      # Plain mutable graph bypasses Marshal.load while preserving full mutation isolation
      mutable_payload = { list: [10, 20], nested: { tag: +"orig" } }
      store.write("mut_key", mutable_payload)
      mutable_payload[:list] << 99
      mutable_payload[:nested][:tag] << "!"
      out1 = store.read("mut_key")
      assert_equal [10, 20], out1[:list]
      assert_equal "orig", out1[:nested][:tag]
      out1[:list] << 77
      out2 = store.read("mut_key")
      assert_equal [10, 20], out2[:list]
      assert_equal 0, marshal_loads, "expected plain mutable Hash/Array graph to bypass Marshal.load"

      # Cached false & nil stay distinguishable from cache miss
      store.write("false_key", false)
      assert store.exist?("false_key")
      assert_equal false, store.read("false_key")
      assert_equal false, store.fetch("false_key") { :miss }

      store.write("nil_key", nil)
      assert store.exist?("nil_key")
      assert_nil store.read("nil_key")
      assert_nil store.fetch("nil_key") { :miss }

      # Deeply frozen shared-reference graphs return zero-copy and preserve identity
      f_leaf = [10, "x".freeze].freeze
      f_graph = [f_leaf, f_leaf].freeze
      store.write("frozen_shared_key", f_graph)
      f_hit = store.read("frozen_shared_key")
      assert_same f_graph, f_hit
      assert_same f_hit[0], f_hit[1]
      assert_equal 0, marshal_loads, "expected frozen shared-reference graph to stay zero-Marshal"

      # ActiveRecord models still round-trip through Marshal
      g = Group.create!(name: "MarshalGroup")
      store.write("record_key", g)
      loaded_g = store.read("record_key")
      assert_equal g.id, loaded_g.id
      assert_equal "MarshalGroup", loaded_g.name
      assert_operator marshal_loads, :>=, 1

      # Built-in objects with custom ivars are excluded from both fast paths (go through Marshal)
      before_ivar_loads = marshal_loads
      ivar_arr = []
      ivar_arr.instance_variable_set(:@meta, ["v1"])
      ivar_arr.freeze
      store.write("ivar_frozen_key", ivar_arr)
      ivar_hit = store.read("ivar_frozen_key")
      assert_operator marshal_loads, :>, before_ivar_loads
      refute_same ivar_arr, ivar_hit
      ivar_hit.instance_variable_get(:@meta) << "mut"
      assert_equal ["v1"], ivar_arr.instance_variable_get(:@meta)

      # Shared-reference DAGs (including 30-deep DAGs) stay O(N) and preserve intra-graph identity
      dag = []
      30.times { dag = [dag, dag] }
      store.write("dag_key", dag)
      dag_hit = store.read("dag_key")
      assert_same dag_hit[0], dag_hit[1]
      refute_same dag, dag_hit

      shared = [1]
      store.write("shared_key", [shared, shared])
      s_hit = store.read("shared_key")
      assert_same s_hit[0], s_hit[1]
      s_hit[0] << 2
      assert_equal [1, 2], s_hit[1]
      assert_equal [1], shared
    ensure
      Marshal.define_singleton_method(:load, orig_load)
    end
  end

  test "frozen schema metadata, O(1) Model#[], inline has_many proxy, ScopeStack, and single-pass where" do
    assert WideItem.schema_coded_columns.frozen?
    assert WideItem.schema_enum_columns.frozen?
    assert WideItem.schema_uuid_query_columns.frozen?
    assert WideItem.schema_json_coder_columns.frozen?
    assert WideItem.schema_column_types.frozen?
    assert WideItem.schema_integer_query_limits.frozen?
    assert_same WideItem.schema_column_types, WideItem.schema_column_types
    assert_same WideItem.schema_integer_query_limits, WideItem.schema_integer_query_limits
    assert_same Group.schema_coded_columns, Group.schema_coded_columns

    g = Group.create!(name: "G1")
    w = WideItem.create!(
      group: g,
      c1: "v1", c2: "v2", c3: "v3", c4: "v4", c5: "v5",
      c6: "v6", c7: "v7", c8: "v8", c9: "v9",
      status: :live,
      occurred_at: Time.utc(2026, 7, 1, 10, 0, 0)
    )

    # O(1) Model#[] reads ivars and falls through for enum/temporal/unloaded checks
    reloaded = WideItem.find(w.id)
    assert_equal "v1", reloaded[:c1]
    assert_equal "v9", reloaded["c9"]
    assert_equal "live", reloaded[:status]
    partial = WideItem.select(:id, :c1).find(w.id)
    assert_equal "v1", partial[:c1]
    assert_raises(ActiveModel::MissingAttributeError) { partial[:c9] }

    # Inline has_many CollectionProxy fast-path preserves dup owner isolation and assoc name check
    loaded_g = Group.includes(:wide_items).find(g.id)
    proxy1 = loaded_g.wide_items
    proxy2 = loaded_g.wide_items
    assert_same proxy1, proxy2
    duped_g = loaded_g.dup
    refute_same proxy1, duped_g.wide_items

    # ScopeStack keeps Db._current_scopes nil outside scoping blocks and active inside
    assert_nil Db._current_scopes
    WideItem.where(c1: "v1").scoping do
      refute_nil Db._current_scopes
      assert_equal [w.id], WideItem.pluck(:id)
    end
    assert_nil Db._current_scopes

    # Single-pass where resolves both plain columns and belongs_to association names
    assert_equal [w.id], WideItem.where(group_id: g.id, c1: "v1").pluck(:id)
    assert_equal [w.id], WideItem.where(group: g, c2: "v2").pluck(:id)
    assert_equal [w.id], WideItem.where.not(c1: "other").where(group: g).pluck(:id)

    # Per-class AssociationProxy slot cache returns frozen slots and invalidates on inherited method changes
    p_a = loaded_g.association(:wide_items)
    p_b = loaded_g.association(:wide_items)
    assert p_a.loaded?
    assert p_b.loaded?
    assert_same Group._rh_assoc_proxy_slots(:wide_items), Group._rh_assoc_proxy_slots(:wide_items)

    base_cls = Class.new(ActiveRecord::Base)
    sub_cls = Class.new(base_cls)
    assert_equal [:@notes_loaded, :@notes_cache, "notes", nil], sub_cls._rh_assoc_proxy_slots(:notes)
    base_cls.define_method(:__notes_cache) { nil }
    assert_equal [:@notes_loaded, :@notes_cache, "notes", :__notes_cache], sub_cls._rh_assoc_proxy_slots(:notes)
    base_cls.remove_method(:__notes_cache)
    assert_equal [:@notes_loaded, :@notes_cache, "notes", nil], sub_cls._rh_assoc_proxy_slots(:notes)
    base_cls.define_method(:rich_text_notes_loaded?) { false }
    assert_equal [:@__rich_text_notes_loaded, :@__rich_text_notes, "rich_text_notes", nil], sub_cls._rh_assoc_proxy_slots(:notes)
    base_cls.remove_method(:rich_text_notes_loaded?)
    assert_equal [:@notes_loaded, :@notes_cache, "notes", nil], sub_cls._rh_assoc_proxy_slots(:notes)
  end

  test "present_db and time_in_zone_of avoid FL_EXIVAR ivars on Time while preserving non-UTC zones" do
    sp = ActiveSupport.find_zone!("America/Sao_Paulo")
    utc = ActiveSupport.find_zone!("UTC")

    t_utc = ActiveSupport.present_in_zone(Time.utc(2026, 6, 15, 12, 0, 0), utc)
    assert_empty t_utc.instance_variables
    assert t_utc.utc?
    assert_same t_utc, ActiveSupport.present_in_zone(t_utc, utc)

    t_sp = ActiveSupport.present_in_zone(Time.utc(2026, 6, 15, 12, 0, 0), sp)
    assert_empty t_sp.instance_variables, "expected WeakMap zone storage without FL_EXIVAR ivars on Time"
    assert_equal(-10800, t_sp.utc_offset)
    assert_same t_sp, ActiveSupport.present_in_zone(t_sp, sp)
    bod = ActiveSupport.beginning_of_day(t_sp)
    assert_equal 0, bod.hour
    assert_equal(-10800, bod.utc_offset)

    # Requested zone name preserved on TimeZone#local (including across GC), and Etc/UTC -> UTC clears registry entry
    tokyo_local = ActiveSupport::TimeZone.lookup(+"Tokyo").local(2026, 1, 1)
    GC.start
    assert_equal "Tokyo", tokyo_local.time_zone.name
    etc_utc = Time.utc(2026, 6, 15, 12, 0, 0).in_time_zone("Etc/UTC")
    assert_equal "Etc/UTC", etc_utc.time_zone.name
    plain_utc = etc_utc.in_time_zone("UTC")
    assert_equal "UTC", plain_utc.time_zone.name
    assert_equal "Etc/UTC", etc_utc.time_zone.name

    # Explicit non-UTC zone survives dup, clone, MemoryStore, Marshal, and GC across DST boundary
    ny_pre_dst = ActiveSupport::TimeZone.lookup(+"America/New_York").local(2026, 3, 7, 12, 0, 0)
    GC.start
    ActiveSupport.use_zone("UTC") do
      marshaled = Marshal.load(Marshal.dump(ny_pre_dst))
      GC.start
      [ny_pre_dst.dup, ny_pre_dst.clone, marshaled].each do |copied|
        assert_empty copied.instance_variables
        assert_equal "America/New_York", copied.time_zone.name
        next_day = ActiveSupport.days_since(copied, 1)
        assert_equal 12, next_day.hour
        assert_equal(-14400, next_day.utc_offset)
      end
      store = Rails::MemoryStore.new
      store.write("ny_nested", { when_at: ny_pre_dst, rec: Group.new(name: "TZ") })
      roundtripped = store.read("ny_nested")[:when_at]
      assert_equal "America/New_York", roundtripped.time_zone.name
      assert_equal(-14400, ActiveSupport.days_since(roundtripped, 1).utc_offset)

      # In-place `.utc` overrides stale non-UTC registry entry on time_zone, elapsed, and days_since
      mut_ny = ny_pre_dst.dup
      mut_ny.utc
      assert mut_ny.utc?
      assert_equal "UTC", mut_ny.time_zone.name
      assert ActiveSupport.elapsed(mut_ny, 3600).utc?
      assert ActiveSupport.days_since(mut_ny, 1).utc?

      # Synthesized default zone ("Etc/UTC") resolves in elapsed/days_since even without tzdata files
      prev_default = ActiveSupport::DEFAULT_ZONE.first
      prev_tzdir = ENV["TZDIR"]
      begin
        ENV["TZDIR"] = "/nonexistent-tzdir-roundhouse-test"
        ActiveSupport.set_default_zone("Etc/UTC")
        t_etc = ActiveSupport.present_db(Time.utc(2026, 6, 15, 12, 0, 0))
        assert_equal "Etc/UTC", t_etc.time_zone.name
        assert ActiveSupport.elapsed(t_etc, 60).utc?
        assert ActiveSupport.days_since(t_etc, 1).utc?
      ensure
        if prev_tzdir.nil?
          ENV.delete("TZDIR")
        else
          ENV["TZDIR"] = prev_tzdir
        end
        ActiveSupport::DEFAULT_ZONE.clear
        ActiveSupport::DEFAULT_ZONE << prev_default if prev_default
      end

      # Custom native Ruby timezone objects bypass both fast paths so mutations do not leak
      custom_zone_cls = Struct.new(:label)
      custom_zone_cls.define_method(:local_to_utc) { |t| t - 3600 }
      custom_zone_cls.define_method(:utc_to_local) { |t| t + 3600 }
      custom_zone_cls.define_method(:abbr) { |_t| label }
      custom_zone_cls.define_method(:name) { label }
      cz = custom_zone_cls.new("Z1")
      t_custom_frozen = Time.new(2026, 1, 1, 0, 0, 0, in: cz).freeze
      t_custom_mut = Time.new(2026, 1, 1, 0, 0, 0, in: cz)
      store.write("custom_tz_frozen", t_custom_frozen)
      store.write("custom_tz_mut", t_custom_mut)
      cz.label = "MUTATED"
      refute_same cz, store.read("custom_tz_frozen").zone
      refute_same cz, store.read("custom_tz_mut").zone

      # Mutating caller-owned zone String after in_time_zone/MemoryStore write does not corrupt cached zone
      mutable_zone = +"America/Chicago"
      t_mut_zone = ActiveSupport.in_time_zone(Time.utc(2026, 6, 15, 12, 0, 0), mutable_zone)
      store.write("mut_zone_str", t_mut_zone)
      mutable_zone.replace("UTC")
      assert_equal "America/Chicago", t_mut_zone.time_zone.name
      assert_equal "America/Chicago", store.read("mut_zone_str").time_zone.name
    end

    # In-place .utc mutation must not trick present_in_zone into keeping wrong offset
    mut = t_sp.dup
    mut.utc
    re_sp = ActiveSupport.present_in_zone(mut, sp)
    assert_equal(-10800, re_sp.utc_offset)

    # Default Etc/UTC zone name survives set_default_zone + GC (stored as retained String)
    prev_default = ActiveSupport.current_zone
    begin
      ActiveSupport.set_default_zone("Etc/UTC")
      t_def = ActiveSupport.present_db(Time.utc(2026, 6, 15, 12, 0, 0))
      ActiveSupport.set_default_zone("UTC")
      3.times { GC.start }
      assert_equal "Etc/UTC", t_def.time_zone.name
    ensure
      ActiveSupport.set_default_zone(prev_default ? prev_default.name : "UTC")
    end
  end

  test "RouteHelpers optional __rh_extra avoids empty Hash allocation while preserving kwargs and optional routes" do
    assert_equal "/groups", RouteHelpers.groups_path
    assert_equal "/groups", RouteHelpers.groups_path(**{})
    assert_equal "/groups?page=2&q=abc", RouteHelpers.groups_path(page: 2, q: "abc")
    assert_equal "/groups/42", RouteHelpers.group_path(42)
    assert_equal "/groups/42", RouteHelpers.group_path(id: 42)
    assert_equal "/groups/42?tab=info", RouteHelpers.group_path(id: 42, tab: "info")
    assert_equal "/groups/42?tab=info#top", RouteHelpers.group_path(42, tab: "info", anchor: "top")
    assert_raises(ActionController::UrlGenerationError) { RouteHelpers.group_path }
    assert_raises(ArgumentError) { RouteHelpers.group_path(42, "stray-positional") }

    # Route with optional positional param keeps **__rh_extra so keyword args never bind to :span
    assert_equal "/top", RouteHelpers.top_path
    assert_equal "/top/week", RouteHelpers.top_path("week")
    assert_equal "/top?q=fast", RouteHelpers.top_path(q: "fast")
    assert_equal "/top/week?q=fast", RouteHelpers.top_path("week", q: "fast")
  end
end
"##,
        )
        .run_test("test/models/perf_phase4_test.rb");

    run.assert_passes();
}
