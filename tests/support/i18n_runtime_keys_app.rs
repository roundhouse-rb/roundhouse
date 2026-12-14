//! A key built at run time answers as i18n 1.15.2 does: an Array's Strings interpolated (`%<name>6s` formatted, none
//! under `skip_interpolation: true`), a stored locale read back
//! whatever the enforcement setting is now, and a value the catalog cannot hold (`[1, 2]`, a fallback locale's Array
//! below a node) refused rather than answered as an empty Hash or by another locale. Shared by
//! `emit_and_run::i18n_runtime_keys` (ruby) and the Spinel lane.

use super::emit_and_run;

const EN_YML: &str = "en:\n  probe:\n    greetings:\n      - \"Hi %{name}\"\n      - \"Bye\"\n      - \"Lit %{not-a-key}\"\n      - \"Pad %<name>6s!\"\n    numbers:\n      - 1\n      - 2\n  menu:\n    title: \"Title\"\n";
const PL_YML: &str = "pl:\n  menu:\n    items:\n      - \"A\"\n";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("config/locales/en.yml", EN_YML)
        .write("config/locales/pl.yml", PL_YML)
        .edit(
            "config/application.rb",
            "    # config.time_zone",
            "    config.i18n.available_locales = %i[en pl]\n    config.i18n.default_locale = :en\n    config.i18n.fallbacks = [ :en ]\n    # config.time_zone",
        )
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            "  validates :title, presence: true\n\n  def self.lookup_with(key, name)\n    I18n.t(key, name: name)\n  end\n\n  def self.lookup_raw(key, name)\n    I18n.t(key, name: name, skip_interpolation: true)\n  end\n\n  def self.lookup(key)\n    I18n.t(key)\n  end\n",
        )
}

pub const SCRIPT: &str = r##"got = Article.lookup_with("probe.greetings", "Ada")
raise "greetings #{got.inspect}" unless got == ["Hi Ada", "Bye", "Lit %{not-a-key}", "Pad    Ada!"]
raw = Article.lookup_raw("probe.greetings", "Ada")
raise "raw #{raw.inspect}" unless raw == ["Hi %{name}", "Bye", "Lit %{not-a-key}", "Pad %<name>6s!"]
I18n.enforce_available_locales = false
I18n.locale = :xx
I18n.enforce_available_locales = true
raise "locale #{I18n.locale.inspect}" unless I18n.locale == :xx
I18n.locale = :en
refused = []
["probe.numbers"].each do |key|
  begin
    got = Article.lookup(key)
    raise "#{key} answered #{got.inspect}"
  rescue NotImplementedError
    refused << key
  end
end
I18n.locale = :pl
begin
  got = Article.lookup("menu")
  raise "menu answered #{got.inspect}"
rescue NotImplementedError
  refused << "menu"
end
I18n.locale = :en
raise "refused #{refused.inspect}" unless refused == ["probe.numbers", "menu"]
puts "runtime keys passed"
"##;
