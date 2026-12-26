//! #944: a counted entry with only `other`, or only `one`, answers the counts it has a form for and raises for the rest,
//! as i18n 1.15.2's simple backend does.

use super::emit_and_run;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "config/application.rb",
            "    # config.time_zone",
            "    config.i18n.available_locales = [:en, :ja]\n    config.i18n.default_locale = :en\n    # config.time_zone",
        )
        .write(
            "config/locales/widgets.yml",
            "en:\n  widgets:\n    count:\n      one: \"%{count} widget\"\n      other: \"%{count} <widgets>\"\n    lone:\n      one: \"just one\"\nja:\n  widgets:\n    count:\n      other: \"%{count}個\"\n    lone:\n      zero: \"none\"\n      other: \"%{count}個\"\n",
        )
        .write("app/views/articles/show.html.erb", "<%= t(\"widgets.count\", count: @article.title.length) %>")
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def self.count_text(count)\n    I18n.t(\"widgets.count\", count: count)\n  end\n\n  def self.lone_text(count)\n    I18n.t(\"widgets.lone\", count: count)\n  end\n\n  def self.named_text(name, count)\n    I18n.t(\"widgets.#{name}\", count: count)\n  end\n",
        )
}

pub const SCRIPT: &str = r##"raises = lambda do |what, form, &text|
  begin
    text.call
  rescue I18n::InvalidPluralizationData => e
    raise "#{what}: #{e.message}" unless e.message.include?("key '#{form}' is missing.")
  else
    raise "#{what} did not raise"
  end
end
same = lambda { |got, want| raise "#{got.inspect} for #{want.inspect}" unless got == want }
I18n.locale = :en
same.call([0, 1, 2].map { |n| Article.count_text(n) }, ["0 <widgets>", "1 widget", "2 <widgets>"])
same.call(Article.lone_text(1), "just one")
same.call(Views::Articles.show(Article.new(title: "ab")), "2 &lt;widgets&gt;")
raises.call("en 2", "other") { Article.lone_text(2) }
I18n.locale = :ja
same.call([0, 2].map { |n| Article.count_text(n) }, ["0個", "2個"])
same.call([0, 2].map { |n| Article.lone_text(n) }, ["none", "2個"])
same.call(Article.named_text("count", 3), "3個")
same.call(Views::Articles.show(Article.new(title: "ab")), "2個")
raises.call("ja 1", "one") { Article.count_text(1) }
raises.call("ja view 1", "one") { Views::Articles.show(Article.new(title: "a")) }
puts "lone plural forms passed"
"##;
