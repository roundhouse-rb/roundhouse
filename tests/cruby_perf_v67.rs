//! CRuby perf v67 tests:
//! - `@__unloaded_mask` Fixnum bitmask unloaded-column guards & O(1) `has_attribute?`
//! - `ActiveSupport._rh_parse_iso8601` + `Time.iso8601` / `Time.xmlschema` parity
//! - `ActiveSupport.now` in-place UTC fast path
//! - `list_predicate` / `integer_list_predicate` `JSON.generate` formatting
//! - Lazy-empty `has_many` batch preloading + zero-alloc `.association(...)` peepholes
//! - `Data.define` kwargs->positional + `to_h.slice` peepholes (preserving custom `to_h`)
//! - Cross-class `strip.downcase` `_rh_split_normalized_uniq` fusion + line cache
//! - `compact.flat_map` + empty-chain short-circuit, lazy `Hash#fetch(k, [])`,
//!   zero-Enumerator `each_with_index` fusions, zero-Array `zip.{each,map}`,
//!   and 2-element `(Int, Int)` / `(Time, Int)` `sort_by` packing with fallback.
//! - Streaming `ActionView::Helpers.safe_join` parity.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCHEMA: &str = r#"ActiveRecord::Schema[8.1].define(version: 1) do
  create_table "items", force: :cascade do |t|
    t.string "title", null: false
    t.text "body"
    t.string "tags"
    t.integer "position", default: 0, null: false
    t.datetime "moved_at"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end

  create_table "notes", force: :cascade do |t|
    t.integer "item_id", null: false
    t.string "text", null: false
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#;

const APPLICATION_RECORD: &str =
    "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

const ITEM_MODEL: &str = r#"class Item < ApplicationRecord
  has_many :notes

  def self.normalize_tag(tag)
    return "" unless tag.is_a?(String)
    tag.strip.downcase
  end
end
"#;

const NOTE_MODEL: &str = r#"class Note < ApplicationRecord
  belongs_to :item
end
"#;

const V67_HELPERS: &str = r###"class V67Helpers
  Link = Data.define(:url, :repo, :number) do
    def label
      "#{repo}##{number}"
    end
  end

  CustomLink = Data.define(:url, :repo, :number) do
    def to_h
      { url: url, custom: true }
    end
  end

  def self.make_link(url, repo, number)
    Link.new(url: url, repo: repo, number: number)
  end

  def self.make_link_reordered(url, repo, number)
    Link.new(number: number, url: url, repo: repo)
  end

  def self.slice_link(link)
    link.to_h.slice(:url, :number)
  end

  def self.extract_links(*texts)
    texts.compact.flat_map do |text|
      s = text.to_s
      next [] unless s.include?("://") && s.match?(/example\.com\//i)
      s.scan(/https:\/\/example\.com\/([a-z0-9_-]+)\/(\d+)/i)
    end.filter_map do |repo, num|
      Link.new(url: "https://example.com/#{repo}/#{num}", repo: repo, number: num.to_i)
    end.uniq { |it| it.url.downcase }
  end

  def self.cross_class_tags(raw)
    raw.split(",").map { |it| Item.normalize_tag(it) }.reject(&:blank?).uniq
  end

  def self.fetch_empty(h, k)
    h.fetch(k, [])
  end

  def self.zip_sum(a, b)
    acc = []
    a.zip(b).each do |x, y|
      acc << (x + (y || 0))
    end
    mapped = a.zip(b).map { _1 * 10 + (_2 || 0) }
    [acc, mapped]
  end

  def self.zip_mutate_block_param(a, b)
    a.zip(b).each { |x, y| x << y }
    :done
  end

  def self.zip_block_local_push(a, b)
    a.zip(b).each do |x, y|
      tmp = []
      tmp << x
      tmp << y
    end
    :done
  end

  def self.ewi_ops(layers, items)
    flat_h = layers.flat_map { |it| it.each_with_index.to_a }.to_h
    direct_h = items.each_with_index.to_h
    direct_a = items.each_with_index.to_a
    summed = items.each_with_index.sum { |el, idx| el * (idx + 1) }
    mapped = items.each_with_index.map { |el, idx| "#{el}:#{idx}" }
    reduced = items.each_with_index.reduce([]) do |list, (el, idx)|
      list << (idx.zero? ? el : list.last + el)
    end
    block_h = items.each_with_index.to_h { |el, idx| [el.to_s, idx] }
    sorted = items.each_with_index.sort_by { |el, idx| [-el, idx] }.map(&:first)
    [flat_h, direct_h, direct_a, summed, mapped, reduced, block_h, sorted]
  end

  def self.sort_pairs(list)
    list.sort_by { |x| [x[0], x[1]] }
  end

  def self.assoc_ops(item, other)
    loaded1 = item.association(:notes).loaded?
    t1 = item.association(:notes).target
    other.association(:notes).target = t1
    loaded2 = other.association(:notes).loaded?
    other.association(:notes).reset
    loaded3 = other.association(:notes).loaded?
    [loaded1, t1, loaded2, loaded3]
  end

  def self.label
    "method-label"
  end

  def self.ewi_conditional_local(items)
    res = items.each_with_index.map do |el, ix|
      label = "first" if ix == 0
      "#{label}-#{el}"
    end
    [res, label]
  end

  def self.flat_map_scalars_and_bare_next(xs)
    xs.compact.flat_map do |x|
      next if x == "skip"
      x.upcase
    end
  end

  def self.ewi_deferred_threads(items)
    items.each_with_index.map { |el, ix| Thread.new { "#{el}:#{ix}" } }.map(&:value)
  end

  SLUG = "[a-z0-9][a-z0-9_-]*".freeze
  ITEM_PATTERN = %r{
    https://example\.org/items/(?<slug>#{SLUG})/(?<num>\d+)
  }xi.freeze

  def self.extract_item_matches(*texts)
    texts.compact.flat_map { |text| text.to_s.to_enum(:scan, ITEM_PATTERN).map { Regexp.last_match } }.map do |m|
      "#{m[:slug]}:#{m[:num]}"
    end
  end

  RX_EXT_OPT = /foo ?/x.freeze
  RX_EXT_CMT = /foo # comment
    ?/x.freeze
  RULES = [[/foo/, "BAR"]].freeze
  PREFIX = "A"
  @scan_calls = 0

  def self.scan_ext_opt(s)
    s.scan(RX_EXT_OPT)
  end

  def self.scan_ext_cmt(s)
    s.scan(RX_EXT_CMT)
  end

  def self.sub_zero_brace(s)
    s.sub(/\Aa{,3}/, "X")
  end

  def self.rules_with_last_match(s)
    out = RULES.reduce(s) { |cur, (pat, rep)| rep.respond_to?(:call) ? cur.sub(pat) { rep.call(Regexp.last_match) } : cur.sub(pat, rep) }
    [out, Regexp.last_match(0)]
  end

  def self.first_present_line(text)
    text.to_s.each_line.map(&:strip).find(&:present?)
  end

  def self.scan_with_prefix(t)
    t.scan(/foo/).map { |x| PREFIX + x }
  end

  def self.scan(t)
    @scan_calls = (@scan_calls || 0) + 1
    [t]
  end

  def self.scan_calls
    @scan_calls || 0
  end

  def self.go(t)
    scan(t)
  end

  def self.go_self(t)
    self.scan(t)
  end

  def self.scan_encoding(t)
    t.to_s.scan(/foo/)
  end

  def self.assoc_loaded_dyn(rec, name)
    rec.association(name).loaded?
  end
end
"###;

#[test]
fn cruby_perf_v67_unloaded_mask_iso8601_data_define_and_peepholes() {
    let run = emit_and_run::empty_app()
        .write("db/schema.rb", SCHEMA)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::Base\nend\n",
        )
        .write("app/models/item.rb", ITEM_MODEL)
        .write("app/models/note.rb", NOTE_MODEL)
        .write("app/models/v67_helpers.rb", V67_HELPERS)
        .write(
            "test/models/perf_v67_test.rb",
            r###"require "test_helper"

class PerfV67Test < ActiveSupport::TestCase
  test "v67 unloaded mask, iso8601, Data.define, peepholes, and safe_join" do
    # 1. Unloaded mask + has_attribute? + write/restore/reload lifecycle
    i1 = Item.create!(title: "A", body: "secret1", tags: "Foo, bar, foo", position: 2, moved_at: Time.utc(2026, 5, 1, 10, 0, 0))
    i2 = Item.create!(title: "B", body: "secret2", tags: "bar", position: 1, moved_at: Time.utc(2026, 5, 1, 9, 0, 0))
    Note.create!(item_id: i1.id, text: "n1")

    light = Item.select(:id, :title, :position, :moved_at).order(:id).to_a
    assert_equal 2, light.length
    assert_equal "A", light[0].title
    assert_equal true, light[0].has_attribute?(:title)
    assert_equal false, light[0].has_attribute?(:body)
    assert_equal false, light[0].has_attribute?(:tags)
    assert_equal "2026-05-01T10:00:00Z", light[0].moved_at.iso8601

    assert_raises(ActiveModel::MissingAttributeError) { light[0].body }

    # Writing loads it; restoring marks it unloaded again; reload clears mask
    light[0].body = "loaded"
    assert_equal true, light[0].has_attribute?(:body)
    assert_equal "loaded", light[0].body
    light[0].restore_attributes
    assert_equal false, light[0].has_attribute?(:body)
    light[0].reload
    assert_equal true, light[0].has_attribute?(:body)
    assert_equal "secret1", light[0].body

    # 2. Lazy-empty has_many preload + zero-alloc .association ops
    pre = Item.includes(:notes).order(:id).to_a
    assert_equal 1, pre[0].notes.to_a.length
    assert_nil pre[1].instance_variable_get(:@notes_cache)
    assert_equal true, pre[1].association(:notes).loaded?
    assert_equal [], pre[1].association(:notes).target

    fresh = Item.find(i2.id)
    loaded1, t1, loaded2, loaded3 = V67Helpers.assoc_ops(pre[0], fresh)
    assert_equal true, loaded1
    assert_equal 1, t1.length
    assert_equal true, loaded2
    assert_equal false, loaded3
    assert_equal true, V67Helpers.assoc_loaded_dyn(pre[0], :notes)
    assert_equal false, V67Helpers.assoc_loaded_dyn(fresh, :notes)

    # 3. Time.iso8601 / Time.xmlschema fast path parity + edge cases
    [
      ["2026-12-26T10:00:00Z", true, 0, 0],
      ["2026-12-26t10:00:00z", true, 0, 0],
      ["2026-12-26T10:00:00.123456Z", true, 0, 123456000],
      ["2026-12-26T10:00:00.5Z", true, 0, 500000000],
      ["2026-12-26T10:00:00-03:00", false, -10800, 0],
      ["2026-12-26T10:00:00.123-03:00", false, -10800, 123000000],
      ["2026-12-26T10:00:00+05:30", false, 19800, 0],
      ["2026-12-26T10:00:00+00:00", false, 0, 0],
      ["2026-12-26T10:00:00-00:00", true, 0, 0],
      ["2024-02-29T23:59:59Z", true, 0, 0],
    ].each do |s, exp_utc, exp_off, exp_nsec|
      t = Time.iso8601(s)
      assert_equal exp_utc, t.utc?, "utc? for #{s}"
      assert_equal exp_off, t.utc_offset, "offset for #{s}"
      assert_equal exp_nsec, t.nsec, "nsec for #{s}"
      assert_equal false, t.frozen?, "unfrozen for #{s}"
      assert_equal t, Time.xmlschema(s), "xmlschema parity for #{s}"
    end

    ["2026-12-26 10:00:00Z", "2026-12-26T10:00:00,5Z", "2026-12-26T10:00:00+24:00", "2026-12-26T10:00:00.Z", "not-a-time"].each do |bad|
      assert_raises(ArgumentError, "expected ArgumentError for #{bad.inspect}") { Time.iso8601(bad) }
    end

    # 4. ActiveSupport.now in-place UTC
    now_t = ActiveSupport.now
    assert_equal true, now_t.utc?
    assert_equal false, now_t.frozen?

    # 5. list_predicate JSON.generate with >= 8 integers
    ids = (1..12).to_a
    sql = Item.where(id: ids).to_sql
    assert_includes sql, "IN (1,2,3,4,5,6,7,8,9,10,11,12)"
    assert_equal 2, Item.where(id: ids).to_a.length

    # 6. Data.define positional + to_h.slice (standard vs custom to_h)
    l1 = V67Helpers.make_link("https://example.com/r/1", "r", 1)
    l2 = V67Helpers.make_link_reordered("https://example.com/r/1", "r", 1)
    assert_equal l1, l2
    assert_equal({ url: "https://example.com/r/1", number: 1 }, V67Helpers.slice_link(l1))
    cl = V67Helpers::CustomLink.new(url: "https://x", repo: "r", number: 9)
    assert_equal({ url: "https://x" }, V67Helpers.slice_link(cl))

    # 7. compact.flat_map + empty-chain short-circuit
    assert_equal [], V67Helpers.extract_links(nil, "no links here")
    links = V67Helpers.extract_links(nil, "see https://example.com/app/42 and https://EXAMPLE.com/app/42", "https://example.com/lib/7")
    assert_equal ["app#42", "lib#7"], links.map(&:label)

    # 8. Cross-class normalize_tag + line cache returns mutable dup
    t_a = V67Helpers.cross_class_tags(" Foo , bar , foo ")
    assert_equal ["foo", "bar"], t_a
    t_a << "mutated"
    assert_equal ["foo", "bar"], V67Helpers.cross_class_tags(" Foo , bar , foo ")

    # 9. Lazy Hash#fetch(k, []) preserves default_proc non-mutation
    dp_hash = Hash.new { |h, k| h[k] = [:mutated] }
    dp_hash[:present] = [:ok]
    assert_equal [:ok], V67Helpers.fetch_empty(dp_hash, :present)
    assert_equal [], V67Helpers.fetch_empty(dp_hash, :missing)
    assert_equal false, dp_hash.key?(:missing)

    # 10. zip.{each, map}
    acc, mapped = V67Helpers.zip_sum([1, 2, 3], [4, 5])
    assert_equal [5, 7, 3], acc
    assert_equal [14, 25, 30], mapped
    boxes = [[1], [2]]
    assert_equal :done, V67Helpers.zip_mutate_block_param(boxes, [3, 4])
    assert_equal [[1, 3], [2, 4]], boxes
    assert_equal :done, V67Helpers.zip_mutate_block_param([], [])
    assert_equal :done, V67Helpers.zip_block_local_push([1, 2], [3, 4])

    # 11. each_with_index fusions
    flat_h, direct_h, direct_a, summed, ewi_map, reduced, block_h, sorted =
      V67Helpers.ewi_ops([[:a, :b], [:c]], [10, 30, 20])
    assert_equal({ a: 0, b: 1, c: 0 }, flat_h)
    assert_equal({ 10 => 0, 30 => 1, 20 => 2 }, direct_h)
    assert_equal [[10, 0], [30, 1], [20, 2]], direct_a
    assert_equal 10 * 1 + 30 * 2 + 20 * 3, summed
    assert_equal ["10:0", "30:1", "20:2"], ewi_map
    assert_equal [10, 40, 60], reduced
    assert_equal({ "10" => 0, "30" => 1, "20" => 2 }, block_h)
    assert_equal [30, 20, 10], sorted
    cond_res, after_label = V67Helpers.ewi_conditional_local(%w[a b c])
    assert_equal ["first-a", "-b", "-c"], cond_res
    assert_equal "method-label", after_label
    assert_equal ["A", nil, "B"], V67Helpers.flat_map_scalars_and_bare_next(["a", nil, "skip", "b"])
    assert_equal ["x:0", "y:1", "z:2"], V67Helpers.ewi_deferred_threads(%w[x y z])

    # 12. sort_by pair packing: (Int, Int), (Time, Int), negative ints, and String fallback
    int_sorted = V67Helpers.sort_pairs([[2, -5], [1, 10], [2, -10], [-3, 0]])
    assert_equal [[-3, 0], [1, 10], [2, -10], [2, -5]], int_sorted
    t_now = Time.utc(2026, 6, 1, 12, 0, 0, 500)
    t_prev = Time.utc(2026, 6, 1, 12, 0, 0, 100)
    time_sorted = V67Helpers.sort_pairs([[t_now, 2], [t_prev, 9], [t_now, 1]])
    assert_equal [[t_prev, 9], [t_now, 1], [t_now, 2]], time_sorted
    str_sorted = V67Helpers.sort_pairs([["b", 2], ["a", 3], ["a", 1]])
    assert_equal [["a", 1], ["a", 3], ["b", 2]], str_sorted

    # 13. ActionView::ViewHelpers.safe_join streaming parity
    joined = ActionView::ViewHelpers.safe_join(["<b>a</b>", ["<i>b</i>".html_safe, nil], 42], "<br>".html_safe)
    assert_equal "&lt;b&gt;a&lt;/b&gt;<br><i>b</i><br><br>42", joined.to_s
    assert_equal true, joined.html_safe?

    # 14. Interpolated regex const + Form C Regexp.last_match + compact.flat_map fusion
    assert_equal [], V67Helpers.extract_item_matches(nil, "no matches here")
    assert_equal ["alpha:12", "beta:99"], V67Helpers.extract_item_matches(nil, "see https://example.org/items/alpha/12", "https://EXAMPLE.ORG/items/beta/99")

    # 15. Query-cache-scoped Fiber[:__rh_assoc_cache] reuse + write/reset/reload invalidation
    owner = Item.find(i1.id)
    Db.query_cache_begin
    begin
      first_read = owner.notes.to_a
      assert_equal ["n1"], first_read.map(&:text)
      second_read = owner.notes
      third_read = owner.notes
      assert_equal true, second_read.equal?(third_read), "expected query-cache reuse of loaded has_many proxy"
      assert_equal true, second_read.first.equal?(first_read.first), "expected identical hydrated record without re-querying"
      # Direct FK write must invalidate Fiber[:__rh_assoc_cache] immediately
      Note.create!(item_id: owner.id, text: "n2")
      after_write = owner.notes.to_a
      assert_equal ["n1", "n2"], after_write.map(&:text)
      # Association reset clears @__held_notes and Fiber[:__rh_assoc_cache]
      owner.instance_variable_set(:@__held_notes, [Note.new(text: "held")])
      owner._rh_assoc_reset(:notes)
      assert_nil owner.instance_variable_get(:@__held_notes)
      assert_equal ["n1", "n2"], owner.notes.to_a.map(&:text)
    ensure
      Db.query_cache_end
    end
    assert_nil Fiber[:__rh_assoc_cache]

    # 16. Ruby parity edge cases for peepholes & pure memo
    assert_equal ["fo"], V67Helpers.scan_ext_opt("fo")
    assert_equal ["fo"], V67Helpers.scan_ext_cmt("fo")
    assert_equal "Xbar", V67Helpers.sub_zero_brace("bar")
    assert_equal ["BAR", "foo"], V67Helpers.rules_with_last_match("foo")
    begin
      old_rs = $/
      $/ = nil
      assert_equal "Alpha\nBeta", V67Helpers.first_present_line("Alpha\nBeta")
    ensure
      $/ = old_rs
    end
    # Self-defined stateful `scan` (implicit or explicit `self.scan`) and mutable constants
    # must not be memoized even when pure memo is enabled.
    Fiber[:__rh_pure_memo] = true
    begin
      assert_equal ["Afoo"], V67Helpers.scan_with_prefix("foo")
      V67Helpers.send(:remove_const, :PREFIX)
      V67Helpers.const_set(:PREFIX, "B")
      assert_equal ["Bfoo"], V67Helpers.scan_with_prefix("foo")
      V67Helpers.go("x")
      V67Helpers.go("x")
      assert_equal 2, V67Helpers.scan_calls
      V67Helpers.go_self("x")
      V67Helpers.go_self("x")
      assert_equal 4, V67Helpers.scan_calls
      # US-ASCII string after equal UTF-8 string must preserve US-ASCII encoding
      utf8_res = V67Helpers.scan_encoding("foo".encode(Encoding::UTF_8))
      ascii_res = V67Helpers.scan_encoding("foo".encode(Encoding::US_ASCII))
      assert_equal Encoding::UTF_8, utf8_res.first.encoding
      assert_equal Encoding::US_ASCII, ascii_res.first.encoding
    ensure
      Fiber[:__rh_pure_memo] = nil
    end
  end
end
"###,
        )
        .run_test("test/models/perf_v67_test.rb");

    run.assert_passes();

    // Verify compiler rewrites fired in emitted Ruby
    let item_rb = std::fs::read_to_string(run.emitted.join("app/models/item.rb"))
        .expect("read emitted item.rb");
    assert!(
        item_rb.contains("@__unloaded_mask && @__unloaded_mask & "),
        "expected @__unloaded_mask bitmask in item.rb"
    );
    let helpers_rb = std::fs::read_to_string(run.emitted.join("app/models/v67_helpers.rb"))
        .expect("read emitted v67_helpers.rb");
    assert!(
        helpers_rb.contains("V67Helpers::Link.new(url, repo, number)")
            || helpers_rb.contains("Link.new(url, repo, number)"),
        "expected positional Link.new in v67_helpers.rb:\n{helpers_rb}"
    );
    assert!(
        helpers_rb.contains("_rh_split_normalized_uniq"),
        "expected cross-class _rh_split_normalized_uniq in v67_helpers.rb:\n{helpers_rb}"
    );
    assert!(
        helpers_rb.contains("_rh_assoc_loaded?"),
        "expected _rh_assoc_loaded? in v67_helpers.rb:\n{helpers_rb}"
    );
    assert!(
        helpers_rb.contains("instance_of?(::V67Helpers::Link)"),
        "expected instance_of?(::V67Helpers::Link) in slice_link:\n{helpers_rb}"
    );
    assert!(
        helpers_rb.contains("_rh_scan_prefiltered") && helpers_rb.contains(":match"),
        "expected Form C _rh_scan_prefiltered(..., :match) in extract_item_matches:\n{helpers_rb}"
    );
}
