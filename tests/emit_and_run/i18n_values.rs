//! `t` landing on an Array, a number or a boolean answers the value as it
//! is, from the first locale of the fallback chain that has it: forem's
//! calendar iterates `t("views.calendar.weekdays")` and passes the number
//! `t("views.tags.moderator.code")` to `tag.code`, mastodon maps
//! `I18n.t("date.order")`, an Array of Symbols in most of rails-i18n's
//! locales and of Strings in `en`. Each was an error. A key whose value
//! differs in kind between locales stays one. Expected values are i18n
//! 1.15.2's for the same files.

use super::emit_and_run;

const EN_YML: &str = "en:
  probe:
    days:
      - \"Mon\"
      - \"Tue\"
    order:
      - :year
      - :month
      - :day
    limit: 123
    ratio: 1.5
    enabled: true
";

const PL_YML: &str = "pl:
  probe:
    days:
      - \"Pn\"
      - \"Wt\"
    order:
      - day
      - month
      - year
";

fn values_app() -> emit_and_run::Overlay {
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
            "  validates :title, presence: true\n\n  def self.days\n    [I18n.t(\"probe.days\"), I18n.with_locale(:pl) { I18n.t(\"probe.days\") }]\n  end\n\n  def self.orders\n    [I18n.t(\"probe.order\"), I18n.with_locale(:pl) { I18n.t(\"probe.order\") }, I18n.with_locale(:pl) { I18n.t(\"probe.order\").map(&:to_sym) }]\n  end\n\n  def self.scalars\n    [I18n.t(\"probe.limit\") + 1, I18n.t(\"probe.ratio\") * 2, I18n.t(\"probe.enabled\"), I18n.with_locale(:pl) { I18n.t(\"probe.limit\") }]\n  end\n",
        )
        .edit(
            "app/views/articles/index.html.erb",
            "<h1",
            "<p id=\"days\"><% t(\"probe.days\").each do |day| %>[<%= day %>]<% end %></p><p id=\"limit\"><%= t(\"probe.limit\") %></p>\n<h1",
        )
        .write(
            "test/controllers/values_controller_test.rb",
            "require \"test_helper\"\n\nclass ValuesControllerTest < ActionDispatch::IntegrationTest\n  test \"a template's values\" do\n    get articles_url\n    assert_includes response.body, \"<p id=\\\"days\\\">[Mon][Tue]</p>\"\n    assert_includes response.body, \"<p id=\\\"limit\\\">123</p>\"\n  end\nend\n",
        )
}

const ASSERTIONS: &str = r##"got = Article.days
raise got.inspect unless got == [["Mon", "Tue"], ["Pn", "Wt"]]
got = Article.orders
raise got.inspect unless got == [[:year, :month, :day], ["day", "month", "year"], [:day, :month, :year]]
got = Article.scalars
raise got.inspect unless got == [124, 3.0, true, 123]
puts "values passed"
"##;

#[test]
fn an_array_a_number_and_a_boolean_answer_as_they_are() {
    values_app().run_ruby(ASSERTIONS).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_array_a_number_and_a_boolean_answer_as_they_are_on_spinel() {
    values_app().run_spinel(ASSERTIONS).assert_passes();
}

#[test]
fn a_template_s_t_answers_a_value_as_it_is() {
    values_app().run_test("test/controllers/values_controller_test.rb").assert_passes();
}

#[test]
fn a_value_whose_kind_differs_between_locales_stays_an_error() {
    let (_emitted, errors) = values_app()
        .write("config/locales/pl.yml", "pl:\n  probe:\n    limit: true\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("`probe.limit` is not a String")), "{errors:#?}");
}

#[test]
fn a_key_passed_in_answers_the_catalogs_value_and_is_not_typed_a_string() {
    let app = || {
        values_app().edit("app/models/article.rb", "  def self.days\n", "  def self.lookup(key)\n    I18n.t(key)\n  end\n\n  def self.first_day\n    lookup(\"probe.days\").first\n  end\n\n  def self.days\n")
    };
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let rbs = std::fs::read_to_string(emitted.join("sig/app/models/article.rbs")).expect("article.rbs");
    let line = rbs.lines().find(|l| l.contains("def self.lookup")).expect("lookup in the sidecar");
    assert!(!line.trim_end().ends_with("-> String"), "{line}");
    app().run_ruby("got = Article.lookup(\"probe.days\")\nraise got.inspect unless got == [\"Mon\", \"Tue\"]\nraise \"first\" unless Article.first_day == \"Mon\"\nputs \"lookup passed\"\n").assert_passes();
}

/// A key chosen by a condition is lowered per branch, and either branch may answer the catalog's value: the method is
/// not typed a String, and the value reaches its caller as it is.
#[test]
fn a_key_split_by_a_condition_answers_the_catalogs_value_from_either_branch() {
    let app = || {
        values_app().edit(
            "app/models/article.rb",
            "  def self.days\n",
            "  def self.pick(flag, a, b)\n    I18n.t(flag ? a : b)\n  end\n\n  def self.first_pick\n    pick(true, \"probe.days\", \"probe.order\").first\n  end\n\n  def self.days\n",
        )
    };
    let (emitted, errors) = app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let rbs = std::fs::read_to_string(emitted.join("sig/app/models/article.rbs")).expect("article.rbs");
    let line = rbs.lines().find(|l| l.contains("def self.pick")).expect("pick in the sidecar");
    assert!(!line.trim_end().ends_with("-> String"), "{line}");
    app()
        .run_ruby("got = [Article.pick(true, \"probe.days\", \"x\"), Article.pick(false, \"x\", \"probe.days\")]\nraise got.inspect unless got == [[\"Mon\", \"Tue\"], [\"Mon\", \"Tue\"]]\nraise \"first\" unless Article.first_pick == \"Mon\"\nputs \"pick passed\"\n")
        .assert_passes();
}

/// An explicit `I18n.t(key)` in a template answers as it does in a model: the receiver makes it no view lookup.
#[test]
fn an_explicit_i18n_t_in_a_template_answers_the_catalogs_value() {
    values_app()
        .edit(
            "app/views/articles/index.html.erb",
            "<p id=\"days\">",
            "<% day_key = \"probe.days\" %><p id=\"first\"><%= I18n.t(day_key).first %></p><p id=\"days\">",
        )
        .edit("test/controllers/values_controller_test.rb", "    get articles_url\n", "    get articles_url\n    assert_includes response.body, \"<p id=\\\"first\\\">Mon</p>\"\n")
        .run_test("test/controllers/values_controller_test.rb")
        .assert_passes();
}
