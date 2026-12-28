//! Runtime parity for TimeZone#at/#parse/[], Time.zone/=, ActionText comma
//! selector lists, Rails::Application#key_generator, Rails::Executor#active?,
//! ActiveRecord::Relation#reset, ActiveRecord::Base#association & refresh
//! broadcasts, String#first/#last/#from/#to, Enumerable#index_by/#index_with,
//! ActiveSupport::Inflector.transliterate / I18n.transliterate, and empty-string
//! JSON column loading.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

const SCRIPT: &str = r##"
def check(label, got, want)
  raise "#{label}: #{got.inspect} (want #{want.inspect})" unless got == want
end

# 1. Time.zone, Time.zone=, TimeZone[], TimeZone#at, TimeZone#parse, TimeZone#local
utc = ActiveSupport::TimeZone["UTC"]
check("TimeZone['UTC'] name", utc.name, "UTC")
check("TimeZone#at", utc.at(1_700_000_000).utc.strftime("%Y-%m-%d %H:%M:%S"), "2023-11-14 22:13:20")
parsed = utc.parse("2026-12-01 10:30:00")
check("TimeZone#parse", parsed.strftime("%Y-%m-%d %H:%M:%S"), "2026-12-01 10:30:00")
ny = ActiveSupport::TimeZone["America/New_York"]
dst_gap = ny.parse("2024-03-10 02:30:00")
check("TimeZone#parse DST gap", dst_gap.strftime("%Y-%m-%d %H:%M:%S %z"), "2024-03-10 03:30:00 -0400")
prev_zone = Time.zone.name
check("Time.zone is named as config.time_zone names it", prev_zone, "Tokyo")
Time.zone = "Tokyo"
check("Time.zone= preserves Rails name", Time.zone.name, "Tokyo")
Time.zone = "America/Sao_Paulo"
check("Time.zone=", Time.zone.name, "America/Sao_Paulo")
check("Time.zone.at offset", Time.zone.at(1_700_000_000).utc_offset, -10800)
check("Time.zone.local", Time.zone.local(2026, 6, 1).strftime("%Y-%m-%d %H:%M:%S %z"), "2026-06-01 00:00:00 -0300")
Time.zone = prev_zone

# 2. ActionText::Fragment comma-separated CSS selectors (including quoted delimiters)
frag = ActionText::Fragment.wrap("<div><h2>One</h2><p>Body</p><h3>Two</h3><h4>Three</h4></div>")
headings = frag.css("h2, h3, h4, h5, h6")
check("ActionText comma css count", headings.length, 3)
check("ActionText comma css names", headings.map(&:name), ["h2", "h3", "h4"])
replaced = frag.replace("h2, h3") { |node| "<strong data-tag=\"#{node.name}\">#{node.inner_html}</strong>" }
check("ActionText comma replace", replaced.to_html.include?("<strong data-tag=\"h2\">One</strong>") && replaced.to_html.include?("<strong data-tag=\"h3\">Two</strong>") && replaced.to_html.include?("<h4>Three</h4>"), true)
quoted_frag = ActionText::Fragment.wrap("<a href='('>A</a><p>P</p>")
check("ActionText quoted paren comma css", quoted_frag.css("a[href='('], p").map(&:name), ["a", "p"])

excluding = ActionText::Fragment.wrap("<a>A</a><b>B</b><p>P</p>")
check("ActionText :not list beside a name", excluding.css("hr, :not(a, b)").map(&:name), ["p"])
check("ActionText chained :not", excluding.css(":not(a):not(b)").map(&:name), ["p"])
refused = begin
  excluding.css(":not(.note)")
  nil
rescue RuntimeError => e
  e.message
end
check("ActionText :not of a class is refused", refused.to_s.include?("unsupported selector"), true)

# 3. Rails.application.key_generator (cached across calls + invalidates on in-place mutation)
mutable_secret = +"secret-one"
Rails.secret_key_base = mutable_secret
kg1 = Rails.application.key_generator
kg2 = Rails.application.key_generator
check("key_generator cached across Rails.application calls", kg1.equal?(kg2), true)
k1 = kg1.generate_key("active_record/encryption", 32)
k2 = kg2.generate_key("active_record/encryption", 32)
check("key_generator length", k1.bytesize, 32)
check("key_generator deterministic", k1, k2)
mutable_secret.replace("secret-two")
k3 = Rails.application.key_generator.generate_key("active_record/encryption", 32)
check("key_generator invalidates on in-place secret mutation", k3 != k1, true)

# 4. Rails.application.executor.active?
check("executor inactive outside wrap", Rails.application.executor.active?, false)
inside = nil
Rails.application.executor.wrap { inside = Rails.application.executor.active? }
check("executor active inside wrap", inside, true)
check("executor inactive after wrap", Rails.application.executor.active?, false)

# 5. ActiveRecord::Relation#reset
rel = Article.where(title: "Resettable")
check("relation empty initially", rel.to_a.length, 0)
a = Article.create!(title: "Resettable", body: "A body long enough to validate.")
check("relation reset returns self", rel.reset.equal?(rel), true)
check("relation reloads after reset", rel.to_a.length, 1)

# 6. ActiveRecord::Base#association proxy
check("association initially unloaded", a.association(:comments).loaded?, false)
check("collection association target [] when unloaded", a.association(:comments).target, [])
a.association(:comments).target = []
check("association loaded after target=", a.association(:comments).loaded?, true)
check("association target returns value", a.association(:comments).target, [])
a.association(:comments).reset
check("association unloaded after reset", a.association(:comments).loaded?, false)
check("association reader returns collection", a.association(:comments).reader.is_a?(Array), true)
rt_proxy = a.association(:rich_text_notes)
check("rich_text association initially unloaded", rt_proxy.loaded?, false)
check("singular rich_text association target nil when unloaded", rt_proxy.target, nil)
rt_proxy.reader
check("rich_text association loaded after reader", rt_proxy.loaded?, true)
rt_proxy.reset
check("rich_text association unloaded after reset", rt_proxy.loaded?, false)

# 7. Turbo refresh broadcasts (preserving explicit attributes)
Broadcasts.reset_log!
Turbo::StreamsChannel.broadcast_refresh_later_to("board_1", request_id: "request-1")
a.broadcast_refresh_to("board_2")
a.broadcast_refresh_later_to("board_3")
a.broadcast_refresh
a.broadcast_refresh_later
check("broadcast_refresh recorded 5 refreshes", Broadcasts.log.count { |b| b[:action] == :refresh }, 5)
check("broadcast_refresh_later_to preserves request_id", Broadcasts.log.first[:attributes], ' request-id="request-1"')

# 8. String#first/#last/#from/#to, Enumerable#index_by/#index_with, transliterate
check("String#first default", "hello".first, "h")
check("String#first(3)", "hello".first(3), "hel")
check("String#first(0)", "hello".first(0), "")
check("String#last default", "hello".last, "o")
check("String#last(2)", "hello".last(2), "lo")
check("String#from(2)", "hello".from(2), "llo")
check("String#to(2)", "hello".to(2), "hel")
check("Enumerable#index_by", ["a", "bb"].index_by(&:length), { 1 => "a", 2 => "bb" })
check("Enumerable#index_with block", [:a, :b].index_with { |k| k.to_s.upcase }, { a: "A", b: "B" })
check("Enumerable#index_with default", [:a, :b].index_with(0), { a: 0, b: 0 })
check("Inflector.transliterate", ActiveSupport::Inflector.transliterate("ação é ótimo café ß Æ Ŋ ŋ × ŉ"), "acao e otimo cafe ss AE NG ng x 'n")
check("Inflector.transliterate NFC", ActiveSupport::Inflector.transliterate("e\u0301"), "e")
bad_utf8 = (+"a\xFFb").force_encoding("UTF-8")
check("Inflector.transliterate invalid utf8", ActiveSupport::Inflector.transliterate(bad_utf8), "a?b")
check("I18n.transliterate", I18n.transliterate("ação é ótimo", replacement: "?"), "acao e otimo")

# 9. RoundhouseJsonColumn.load on empty string and SQLite NUMERIC-affinity scalars
check("json column nil", RoundhouseJsonColumn.load(nil), nil)
check("json column empty string", RoundhouseJsonColumn.load(""), nil)
check("json column object", RoundhouseJsonColumn.load('{"a":1}'), { "a" => 1 })
check("json column integer scalar", RoundhouseJsonColumn.load(9), 9)
check("json column float scalar", RoundhouseJsonColumn.load(3.5), 3.5)
check("json column true scalar", RoundhouseJsonColumn.load(true), true)
check("json column false scalar", RoundhouseJsonColumn.load(false), false)
check("json store integer scalar", RoundhouseJsonColumn.load_store(9), {})

puts "runtime_parity_ok"
"##;

const PROBE: &str = r#"module RuntimeProbe
  def self.touch
    ActionText::Fragment.wrap("<h2>Hi</h2>").css("h2, h3")
    ActiveSupport::Inflector.transliterate("ação")
    Article.where(title: "x").reset
    RoundhouseJsonColumn.load("")
    Turbo::StreamsChannel.broadcast_refresh_later_to("seed")
  end
end
"#;

#[test]
fn runtime_parity_time_zone_actiontext_ar_as_executor_json_on_ruby() {
    let run = emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "    t.string \"title\"\n",
            "    t.string \"title\"\n    t.json \"meta\"\n",
        )
        .edit(
            "db/schema.rb",
            "  create_table \"articles\"",
            "  create_table \"action_text_rich_texts\", force: :cascade do |t|\n    t.string \"name\", null: false\n    t.text \"body\"\n    t.string \"record_type\", null: false\n    t.bigint \"record_id\", null: false\n    t.datetime \"created_at\", null: false\n    t.datetime \"updated_at\", null: false\n  end\n\n  create_table \"articles\"",
        )
        .edit(
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n  has_rich_text :notes\n",
        )
        .edit("config/application.rb", "    config.load_defaults 8.1\n", "    config.load_defaults 8.1\n    config.time_zone = \"Tokyo\"\n")
        .write("lib/runtime_probe.rb", PROBE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("runtime_parity_ok"), "{}", run.stdout);
}
