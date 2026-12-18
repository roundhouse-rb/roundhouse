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

# 1. Time.zone, Time.zone=, TimeZone[], TimeZone#at, TimeZone#parse
utc = ActiveSupport::TimeZone["UTC"]
check("TimeZone['UTC'] name", utc.name, "UTC")
check("TimeZone#at", utc.at(1_700_000_000).utc.strftime("%Y-%m-%d %H:%M:%S"), "2023-11-14 22:13:20")
parsed = utc.parse("2026-12-01 10:30:00")
check("TimeZone#parse", parsed.strftime("%Y-%m-%d %H:%M:%S"), "2026-12-01 10:30:00")
prev_zone = Time.zone.name
Time.zone = "America/Sao_Paulo"
check("Time.zone=", Time.zone.name, "America/Sao_Paulo")
check("Time.zone.at offset", Time.zone.at(1_700_000_000).utc_offset, -10800)
Time.zone = prev_zone

# 2. ActionText::Fragment comma-separated CSS selectors
frag = ActionText::Fragment.wrap("<div><h2>One</h2><p>Body</p><h3>Two</h3><h4>Three</h4></div>")
headings = frag.css("h2, h3, h4, h5, h6")
check("ActionText comma css count", headings.length, 3)
check("ActionText comma css names", headings.map(&:name), ["h2", "h3", "h4"])
replaced = frag.replace("h2, h3") { |node| "<strong data-tag=\"#{node.name}\">#{node.inner_html}</strong>" }
check("ActionText comma replace", replaced.to_html.include?("<strong data-tag=\"h2\">One</strong>") && replaced.to_html.include?("<strong data-tag=\"h3\">Two</strong>") && replaced.to_html.include?("<h4>Three</h4>"), true)

# 3. Rails.application.key_generator
Rails.secret_key_base = "secret-one"
k1 = Rails.application.key_generator.generate_key("active_record/encryption", 32)
k2 = Rails.application.key_generator.generate_key("active_record/encryption", 32)
check("key_generator length", k1.bytesize, 32)
check("key_generator deterministic", k1, k2)
Rails.secret_key_base = "secret-two"
k3 = Rails.application.key_generator.generate_key("active_record/encryption", 32)
check("key_generator tracks secret_key_base", k3 != k1, true)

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
check("association target nil when unloaded", a.association(:comments).target, nil)
a.association(:comments).target = []
check("association loaded after target=", a.association(:comments).loaded?, true)
check("association target returns value", a.association(:comments).target, [])
a.association(:comments).reset
check("association unloaded after reset", a.association(:comments).loaded?, false)
check("association reader returns collection", a.association(:comments).reader.is_a?(Array), true)

# 7. Turbo refresh broadcasts
Broadcasts.reset_log!
Turbo::StreamsChannel.broadcast_refresh_later_to("board_1")
a.broadcast_refresh_to("board_2")
a.broadcast_refresh_later_to("board_3")
a.broadcast_refresh
a.broadcast_refresh_later
check("broadcast_refresh recorded 5 refreshes", Broadcasts.log.count { |b| b[:action] == :refresh }, 5)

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
check("Inflector.transliterate", ActiveSupport::Inflector.transliterate("ação é ótimo café ß Æ"), "acao e otimo cafe ss AE")
check("I18n.transliterate", I18n.transliterate("ação é ótimo", replacement: "?"), "acao e otimo")

# 9. RoundhouseJsonColumn.load on empty string
check("json column nil", RoundhouseJsonColumn.load(nil), nil)
check("json column empty string", RoundhouseJsonColumn.load(""), nil)
check("json column object", RoundhouseJsonColumn.load('{"a":1}'), { "a" => 1 })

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
            "app/models/article.rb",
            "  has_many :comments, dependent: :destroy\n",
            "  has_many :comments, dependent: :destroy\n  has_rich_text :notes\n",
        )
        .write("lib/runtime_probe.rb", PROBE)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("runtime_parity_ok"), "{}", run.stdout);
}
