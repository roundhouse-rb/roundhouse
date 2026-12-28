//! CRuby optimizations for ActiveSupport::JSON (`time_json` xmlschema(3) +
//! single-pass AS_FAST_CODER), zero-Regexp `parse_db_time`, RCU `find_zone!`,
//! ViewHelpers `attr_escape`/`link_to`, frozen `Mime::Type` + memoized
//! `Request#format`, first-byte `blank?`, and Relation CoW `@scope_attributes` /
//! targeted `unscope`.

#[path = "support/prerequisite.rs"]
#[allow(dead_code)]
mod prerequisite;

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

#[test]
fn cruby_perf_time_json_coder_view_helpers_and_relation_cow() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            r#"ActiveRecord::Schema[8.1].define(version: 2026_01_01_000001) do
  create_table "tasks" do |t|
    t.string "title", null: false
    t.string "status", null: false
    t.integer "priority", default: 0, null: false
    t.datetime "due_at"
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
        .write("app/models/task.rb", "class Task < ApplicationRecord\nend\n")
        .run_ruby(
            r##"
def assert_eq(expected, actual, msg = nil)
  raise "#{msg || 'mismatch'}: expected #{expected.inspect}, got #{actual.inspect}" unless expected == actual
end

# 1. ActiveSupport::JSON.time_json + AS_FAST_CODER single-pass encoding
t_utc = Time.utc(2026, 6, 15, 12, 34, 56, 789_999)
t_off = Time.new(2026, 6, 15, 12, 34, 56 + 0.789999r, "-03:00")
t_zero = Time.new(2026, 1, 15, 12, 34, 56 + 0.123456r, "+00:00")
assert_eq("2026-06-15T12:34:56.789Z", ActiveSupport::JSON.time_json(t_utc))
assert_eq("2026-06-15T12:34:56.789-03:00", ActiveSupport::JSON.time_json(t_off))
ActiveSupport.use_zone("Europe/London") do
  assert_eq("2026-01-15T12:34:56.123+00:00", ActiveSupport::JSON.time_json(t_zero))
end
ActiveSupport.use_zone("UTC") do
  assert_eq("2026-01-15T12:34:56.123Z", ActiveSupport::JSON.time_json(t_zero))
end
assert_eq("2026-06-15T12:34:56.789Z", t_utc.as_json)

# Verify ActionController::JsonRender encodes Hash/Array with Time & NaN in one pass
encoded = ActionController::JsonRender.encode_escaped({ at: t_utc, score: Float::NAN, tag: :ok, html: "<a>&</a>" })
assert_eq('{"at":"2026-06-15T12:34:56.789Z","score":null,"tag":"ok","html":"\u003ca\u003e\u0026\u003c/a\u003e"}', encoded)
assert_eq(encoded, ActiveSupport::JSON.encode({ at: t_utc, score: Float::NAN, tag: :ok, html: "<a>&</a>" }))
assert_eq(
  '{"at":"2026-06-15T12:34:56.789Z","score":null,"tag":"ok","html":"<a>&</a>"}',
  ActionController::JsonRender.encode({ at: t_utc, score: Float::NAN, tag: :ok, html: "<a>&</a>" }, false)
)

# An object is its as_json: its instance variables, none here
assert_eq('{"bad":{}}', ActiveSupport::JSON.encode({ bad: Object.new }))

# 2. Zero-Regexp parse_db_time + RCU find_zone! cache
t1 = ActiveSupport.parse_db_time("2026-06-15 12:34:56.789123")
assert_eq(2026, t1.year)
assert_eq(6, t1.month)
assert_eq(15, t1.day)
assert_eq(12, t1.hour)
assert_eq(34, t1.min)
assert_eq(56, t1.sec)
assert_eq(789_123, t1.usec)

t2 = ActiveSupport.parse_db_time("2026-06-15T08:09:10.5")
assert_eq(500_000, t2.usec)
t3 = ActiveSupport.parse_db_time("2026-06-15 08:09:10")
assert_eq(0, t3.usec)
t4 = ActiveSupport.parse_db_time("2026-06-15 08:09:10.123456789")
assert_eq(123_456, t4.usec)
t5 = ActiveSupport.parse_db_time("2026-06-15T08:09:10Z")
assert_eq(8, t5.hour)

# find_zone! RCU cache avoids repeated disk reads when ENV["TZDIR"] is unset
prev_tzdir = ENV["TZDIR"]
ENV.delete("TZDIR")
begin
  z1 = ActiveSupport.find_zone!("America/New_York")
  disk_reads = 0
  orig_binread = File.method(:binread)
  File.define_singleton_method(:binread) do |*args|
    disk_reads += 1
    orig_binread.call(*args)
  end
  begin
    z2 = ActiveSupport.find_zone!("America/New_York")
    raise "expected cached TimeZoneData identity" unless z1.equal?(z2)
    assert_eq(0, disk_reads, "cached find_zone! should not hit disk")
  ensure
    File.define_singleton_method(:binread, orig_binread)
  end
ensure
  ENV["TZDIR"] = prev_tzdir unless prev_tzdir.nil?
end

# 3. ViewHelpers attr_escape and link_to
assert_eq("a&quot;b&amp;c&lt;d&gt;", ActionView::ViewHelpers.attr_escape('a"b&c<d>'))
assert_eq("<b>&quot;x&quot;</b>", ActionView::ViewHelpers.attr_escape('<b>"x"</b>'.html_safe))
assert_eq('<a href="/tasks/1">View &amp; Edit</a>', ActionView::ViewHelpers.link_to("View & Edit", "/tasks/1"))
assert_eq('<a class="btn" href="/tasks/1">Go</a>', ActionView::ViewHelpers.link_to("Go", "/tasks/1", class: "btn"))
assert_eq('<a href="/override">Go</a>', ActionView::ViewHelpers.link_to("Go", "/ignored", "href" => "/override"))
blk_link = ActionView::ViewHelpers.link_to("/tasks/2", class: "x") { "<b>Hi</b>" }
assert_eq('<a class="x" href="/tasks/2">&lt;b&gt;Hi&lt;/b&gt;</a>', blk_link)
raise "expected block link_to to return html_safe" unless blk_link.html_safe?

# 4. Frozen Mime::Type singletons + memoized Request#format
m_html = Mime::Type.lookup_by_extension(:html)
raise "expected frozen Mime::Type singleton" unless m_html.frozen? && m_html.equal?(Mime::Type.lookup("text/html"))
req = ActionDispatch::Request.new({ "REQUEST_METHOD" => "GET", "PATH_INFO" => "/tasks", "HTTP_ACCEPT" => "application/json" }, {})
f1 = req.format
f2 = req.format
raise "expected memoized frozen JSON Mime::Type" unless f1.equal?(f2) && f1.json? && f1.frozen?
req.format = :html
f3 = req.format
raise "expected format= to invalidate memoized @format_mime" unless f3.html? && f3.equal?(m_html)

# 5. First-byte String#blank? and ActiveSupport.blank? (including invalid encoding rejection)
["a", "0", "!", "~", "hello", "  x", "\u00a0x"].each do |s|
  raise "expected #{s.inspect} not blank" if s.blank? || ActiveSupport.blank?(s)
end
["", " ", "\t\r\n", "\u3000", " \t ".encode("UTF-16LE")].each do |s|
  raise "expected #{s.inspect} blank" unless s.blank? && ActiveSupport.blank?(s)
end
raise "expected UTF-16LE non-blank false" if "abc".encode("UTF-16LE").blank? || ActiveSupport.blank?("abc".encode("UTF-16LE"))
bad_utf8 = "a\xFF".b.force_encoding("UTF-8")
raised_str_blank = false
begin
  bad_utf8.blank?
rescue ArgumentError
  raised_str_blank = true
end
raise "expected ArgumentError for invalid UTF-8 String#blank?" unless raised_str_blank
raised_as_blank = false
begin
  ActiveSupport.blank?(bad_utf8)
rescue ArgumentError
  raised_as_blank = true
end
raise "expected ArgumentError for invalid UTF-8 ActiveSupport.blank?" unless raised_as_blank

# 6. Relation CoW @scope_attributes and targeted unscope without own_lists
Task.create!(title: "A", status: "open", priority: 1)
Task.create!(title: "B", status: "closed", priority: 2)
base = Task.where(status: "open").order(priority: :desc).group(:status)
assert_eq(ActiveRecord::Relation::NO_HASH, Task.all.scope_attributes)
raise "expected NO_HASH identity on fresh Relation" unless Task.all.scope_attributes.equal?(ActiveRecord::Relation::NO_HASH)

unscoped_order = base.unscope(:order)
assert_eq(1, unscoped_order.to_a.length)
assert_eq(1, base.instance_variable_get(:@orders).length, "unscope(:order) must not mutate parent orders")
assert_eq(0, unscoped_order.instance_variable_get(:@orders).length)

# unscope(:order) preserves @reordering flag for subsequent merge
reordered_scope = Task.reorder(:priority).unscope(:order).order(:title)
assert_eq(true, reordered_scope.instance_variable_get(:@reordering))
merged_sql = Task.order(:id).merge(reordered_scope).to_sql
raise "expected merge to replace ordering with title, got: #{merged_sql}" unless merged_sql.include?("ORDER BY") && !merged_sql.include?("\"id\"")

# unscope(:lock) and unscope(:readonly) clear state without raising
locked_ro = Task.lock.readonly
assert_eq("", locked_ro.unscope(:lock).instance_variable_get(:@lock_clause))
assert_eq(false, locked_ro.unscope(:readonly).instance_variable_get(:@readonly))

# time_json zone-name precedence when zone == "UTC" with non-zero offset
prev_tz = ENV["TZ"]
ENV["TZ"] = "UTC-3"
begin
  t_utc_name = Time.local(2026, 1, 15, 12, 34, 56, 123456)
  if t_utc_name.zone == "UTC"
    assert_eq("2026-01-15T12:34:56.123Z", ActiveSupport::JSON.time_json(t_utc_name))
  end
ensure
  prev_tz.nil? ? ENV.delete("TZ") : (ENV["TZ"] = prev_tz)
end

unscoped_group = base.unscope(:group)
assert_eq(1, base.instance_variable_get(:@groups).length, "unscope(:group) must not mutate parent groups")
assert_eq(0, unscoped_group.instance_variable_get(:@groups).length)

unscoped_where = base.unscope(:where)
assert_eq(2, unscoped_where.unscope(:group).to_a.length)
assert_eq(1, base.to_a.length, "unscope(:where) must not mutate parent wheres")
raise "expected unscope(:where) to reset scope_attributes to NO_HASH" unless unscoped_where.scope_attributes.equal?(ActiveRecord::Relation::NO_HASH)

puts "OK"
"##,
        )
        .assert_passes();
}
