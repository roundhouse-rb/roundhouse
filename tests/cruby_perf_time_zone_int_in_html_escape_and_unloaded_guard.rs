//! CRuby fast paths for TimeZoneData / `present_db` / `present`, all-Integer
//! SQL `IN (...)` list formatting, plain-String `html_escape`, inline
//! `@__unloaded_columns` guards, and nil short-circuiting on temporal readers.

#[path = "support/prerequisite.rs"]
#[allow(dead_code)]
mod prerequisite;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn cruby_perf_time_zone_int_in_html_escape_and_unloaded_guard() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "notes" do |t|
    t.string "title", null: false
    t.string "body"
    t.datetime "archived_at"
    t.datetime "created_at", null: false
    t.datetime "updated_at", null: false
  end
end
"#,
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/note.rb",
            "class Note < ApplicationRecord\nend\n",
        )
        .run_ruby(
            r##"
def assert_eq(expected, actual, msg = nil)
  raise "#{msg || 'mismatch'}: expected #{expected.inspect}, got #{actual.inspect}" unless expected == actual
end

# 1. Emitted Note model uses inline `@__unloaded_mask` bitmask guard and `@archived_at_raw.nil?` short-circuit
note_rb = File.read("app/models/note.rb")
raise "expected inline unloaded mask guard in note.rb" unless note_rb.include?("@__unloaded_mask && @__unloaded_mask & ")
raise "expected nil short-circuit on @archived_at_raw in note.rb" unless note_rb.include?("@archived_at_raw.nil?")

# 2. Partial select skips _missing_attribute on loaded columns, raises on unloaded columns, and skips parse_db_time on NULL timestamps
n1 = Note.create!(title: "First", body: "Secret", archived_at: nil)
n2 = Note.create!(title: "Second", body: "Text", archived_at: Time.utc(2026, 5, 1, 12, 30, 0))

partial = Note.select(:id, :title, :archived_at).order(:id).to_a
assert_eq(2, partial.length)

missing_calls = 0
orig_missing = ActiveRecord::Base.instance_method(:_missing_attribute)
ActiveRecord::Base.define_method(:_missing_attribute) do |col|
  missing_calls += 1
  orig_missing.bind_call(self, col)
end

parse_calls = 0
orig_parse = ActiveSupport.method(:parse_db_time)
ActiveSupport.define_singleton_method(:parse_db_time) do |raw|
  parse_calls += 1
  orig_parse.call(raw)
end

begin
  assert_eq("First", partial[0].title)
  assert_eq(nil, partial[0].archived_at)
  assert_eq(0, missing_calls, "loaded columns should not call _missing_attribute")
  assert_eq(0, parse_calls, "NULL temporal column should not call parse_db_time")

  # Reading an unloaded column still calls _missing_attribute and raises MissingAttributeError
  raised_missing = false
  begin
    partial[0].body
  rescue ActiveModel::MissingAttributeError
    raised_missing = true
  end
  raise "expected MissingAttributeError for unloaded :body" unless raised_missing
  assert_eq(1, missing_calls)

  # Non-null temporal column parses once and presents in current zone
  t = partial[1].archived_at
  assert_eq(2026, t.year)
  assert_eq(12, t.hour)
  assert_eq(1, parse_calls)
  assert_eq(t, partial[1].archived_at)
  assert_eq(1, parse_calls, "second read should hit @__t_archived_at memo")

  # Unloaded temporal column still raises MissingAttributeError before nil? short-circuit
  partial_no_arch = Note.select(:id, :title).where(id: n1.id).first
  raised_unloaded_time = false
  begin
    partial_no_arch.archived_at
  rescue ActiveModel::MissingAttributeError
    raised_unloaded_time = true
  end
  raise "expected MissingAttributeError for unloaded :archived_at" unless raised_unloaded_time
ensure
  ActiveRecord::Base.define_method(:_missing_attribute, orig_missing)
  ActiveSupport.define_singleton_method(:parse_db_time, orig_parse)
end

# 3. TimeZoneData cached flags, O(1) tail offset, and UTC / non-UTC present_db & present parity
z_utc = ActiveSupport.find_zone!("UTC")
assert_eq(true, z_utc._rh_is_utc?)
assert_eq(0, z_utc._rh_offset_at(Time.utc(2026, 6, 1).to_i))

frozen_t = Time.utc(2026, 6, 1, 15, 0, 0).freeze
ActiveSupport.use_zone("UTC") do
  p_db = ActiveSupport.present_db(frozen_t)
  assert_eq(false, p_db.frozen?, "present_db must return an unfrozen Time")
  assert_eq(true, p_db.utc?)
  assert_eq(frozen_t, p_db)
  p_now = ActiveSupport.present(frozen_t)
  assert_eq(false, p_now.frozen?)
  assert_eq(frozen_t, p_now)
end

ActiveSupport.use_zone("America/Sao_Paulo") do
  z_sp = ActiveSupport.current_zone
  assert_eq(false, z_sp._rh_is_utc?)
  assert_eq(-10800, z_sp._rh_offset_at(frozen_t.to_i))
  p_sp = ActiveSupport.present_db(frozen_t)
  assert_eq(-10800, p_sp.utc_offset)
  assert_eq(12, p_sp.hour)
end

# 4. All-Integer IN (...) list skips per-element escape_value while preserving SQL & mixed-list behavior
esc_calls = 0
orig_esc = SqliteAdapter.method(:escape_value)
SqliteAdapter.define_singleton_method(:escape_value) do |v|
  esc_calls += 1
  orig_esc.call(v)
end
begin
  sql = Note.where(id: [n1.id, n2.id]).to_sql
  assert_eq(true, sql.include?("IN (#{n1.id}, #{n2.id})"), "expected IN list SQL, got #{sql}")
  assert_eq(0, esc_calls, "homogeneous Integer IN list should use Array#join directly")
  assert_eq([n1.id, n2.id], Note.where(id: [n1.id, n2.id]).order(:id).pluck(:id))
  # ActiveRecord::Base elements still coerce to primary key
  assert_eq([n1.id, n2.id], Note.where(id: [n1, n2]).order(:id).pluck(:id))
ensure
  SqliteAdapter.define_singleton_method(:escape_value, orig_esc)
end

# 5. ActionView::ViewHelpers.html_escape preserves SafeString, singleton-marked Strings, and custom to_s parity
assert_eq("a&lt;b&gt;&amp;&quot;&#39;", ActionView::ViewHelpers.html_escape("a<b>&\"'"))
assert_eq("<b>safe</b>", ActionView::ViewHelpers.html_escape("<b>safe</b>".html_safe))
marked = +"<em>raw</em>"
marked.define_singleton_method(:html_safe?) { true }
assert_eq("<em>raw</em>", ActionView::ViewHelpers.html_escape(marked))
custom_safe = Object.new
custom_safe.define_singleton_method(:to_s) { "<i>ok</i>".html_safe }
assert_eq("<i>ok</i>", ActionView::ViewHelpers.html_escape(custom_safe))
assert_eq("42", ActionView::ViewHelpers.html_escape(42))

puts "OK"
"##,
        )
        .assert_passes();
}
