//! `store_accessor :col, :key` over a JSON column.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

fn widgets(model: &str) -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n    t.json \"preferences\"\n    t.json \"details\"\n    t.json \"value\"\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", model)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

const PROBE: &str = r##"w = Widget.new(title: "a")
got = [w.theme, w.preferences]
raise "new: #{got.inspect}" unless got == [nil, {}]
w.theme = "dark"
w.details_features = ["x"]
w.zone_tz = "UTC"
got = [w.theme, w.preferences, w.details]
raise "set: #{got.inspect}" unless got == ["dark", { "theme" => "dark" }, { "features" => ["x"], "zone" => "UTC" }]
w.save!
r = Widget.find(w.id)
got = [r.theme, r.font, r.details_features, r.zone_tz, r.preferences, r.details]
raise "found: #{got.inspect}" unless got == ["dark", nil, ["x"], "UTC", { "theme" => "dark" }, { "features" => ["x"], "zone" => "UTC" }]
r.font = "mono"
r.save!
got = Widget.find(w.id).preferences
raise "resaved: #{got.inspect}" unless got == { "theme" => "dark", "font" => "mono" }
"##;

/// The expected values are ActiveRecord 8.1.4's answers (sqlite3, the same schema and model).
#[test]
fn a_store_accessor_reads_and_writes_its_key_in_the_json_column() {
    widgets(
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, :font\n  store_accessor :details, [:features], prefix: true\n  store_accessor :details, :zone, suffix: :tz\nend\n",
    )
    .run_ruby(PROBE)
    .assert_passes();
}

/// The declaration in a concern's `included do`, carried to the including model.
#[test]
fn a_store_accessor_in_a_concern_is_the_includers() {
    widgets("class Widget < ApplicationRecord\n  include Themed\n  store_accessor :details, [:features], prefix: true\n  store_accessor :details, :zone, suffix: :tz\nend\n")
        .write(
            "app/models/concerns/themed.rb",
            "module Themed\n  extend ActiveSupport::Concern\n\n  included do\n    store_accessor :preferences, :theme, :font\n  end\nend\n",
        )
        .run_ruby(PROBE)
        .assert_passes();
}

/// A model's own method keeps its body, and its `super` is the store's: Rails defines the accessors in a module the
/// class includes.
#[test]
fn the_models_own_accessor_wins_and_its_super_is_the_stores() {
    widgets(
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, :font\n\n  def theme = super || \"light\"\n\n  def theme=(value)\n    super(value.upcase)\n  end\n\n  def font\n    \"own\"\n  end\nend\n",
    )
    .run_ruby(
        r##"w = Widget.new
raise "default: #{w.theme.inspect}" unless w.theme == "light"
w.theme = "dark"
w.font = "mono"
got = [w.theme, w.font, w.preferences]
raise "own: #{got.inspect}" unless got == ["DARK", "own", { "theme" => "DARK", "font" => "mono" }]
"##,
    )
    .assert_passes();
}

/// A later declaration of the same accessor replaces the earlier one's, as Rails redefines it; and a column named
/// `value` is read as the column in the writer, not as its parameter.
#[test]
fn a_later_declaration_wins_and_a_column_named_value_is_the_column() {
    widgets("class Widget < ApplicationRecord\n  store_accessor :preferences, :theme\n  store_accessor :details, :theme\n  store_accessor :value, :mode\nend\n")
        .run_ruby(
            r##"w = Widget.new
w.theme = "dark"
w.mode = "on"
got = [w.preferences, w.details, w.theme, w.value, w.mode]
raise "got: #{got.inspect}" unless got == [nil, { "theme" => "dark" }, "dark", { "mode" => "on" }, "on"]
"##,
        )
        .assert_passes();
}

/// The declarations left unexpanded stay errors: a splatted key list, an option Rails has no affix for or doesn't take, a column that
/// isn't JSON, and `serialize … coder: JSON`, whose value Rails turns indifferent.
#[test]
fn an_unexpanded_store_accessor_stays_an_error() {
    let cases = [
        "class Widget < ApplicationRecord\n  KEYS = %i[theme]\n  store_accessor :preferences, *KEYS\nend\n",
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, default: 1\nend\n",
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, default: nil\nend\n",
        "class Widget < ApplicationRecord\n  store_accessor :title, :theme\nend\n",
        "class Widget < ApplicationRecord\n  serialize :title, coder: JSON\n  store_accessor :title, :theme\nend\n",
        // An accessor named like a column: Rails' store takes the name over, `new(title: …)` included.
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :title\nend\n",
    ];
    for model in cases {
        let errors = widgets(model).check_errors();
        assert!(
            errors.iter().any(|e| e.contains("`store_accessor` in the body of `Widget` is not modelled")),
            "{model}\n{errors:#?}"
        );
    }
}

/// A bare `super` in an override taking a rest parameter passes it splatted (an empty `**options` passes nothing),
/// and of two definitions of an accessor the last is the one Ruby keeps.
#[test]
fn a_rest_parameters_super_splats_and_the_last_definition_wins() {
    widgets(
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, :font\n\n  def theme=(*values, **options)\n    super\n  end\n\n  def font\n    \"old\"\n  end\n\n  def font(**options)\n    super || \"sans\"\n  end\nend\n",
    )
    .run_ruby(
        r##"w = Widget.new
raise "default: #{w.font.inspect}" unless w.font == "sans"
w.theme = "dark"
w.font = "mono"
got = [w.theme, w.font, w.preferences]
raise "got: #{got.inspect}" unless got == ["dark", "mono", { "theme" => "dark", "font" => "mono" }]
"##,
    )
    .assert_passes();
}

/// An override's `super(...)` with the store accessor's arguments is the store's whatever the override takes; a bare
/// `super` in one that takes other arguments passes those, and stays as written: Rails raises ArgumentError, the
/// emitted Ruby NoMethodError.
#[test]
fn an_overrides_super_passes_the_stores_arguments() {
    widgets(
        "class Widget < ApplicationRecord\n  store_accessor :preferences, :theme, :font\n\n  def theme(fallback = \"light\") = super() || fallback\n\n  def font(fallback = \"sans\")\n    super || fallback\n  end\n\n  def font=(value, other = nil)\n    super(value.upcase)\n  end\nend\n",
    )
    .run_ruby(
        r##"w = Widget.new
got = [w.theme, w.theme("x")]
raise "default: #{got.inspect}" unless got == ["light", "x"]
w.theme = "dark"
w.font = "mono"
got = [w.theme, w.preferences]
raise "set: #{got.inspect}" unless got == ["dark", { "theme" => "dark", "font" => "MONO" }]
begin
  w.font
  raise "a bare super with other arguments ran"
rescue ArgumentError, NoMethodError
end
"##,
    )
    .assert_passes();
}

const TEXT_STORE_MODEL: &str = "  store :prefs, accessors: [:tags, :n], coder: JSON, suffix: :pref
  store :late, accessors: [:old], accessors: [:new], coder: JSON
  serialize :extra, coder: JSON

  def add_tag(name)
    prefs[:tags] << name
    self.n_pref += 1
    self.extra = (extra || []) + [name]
    [tags_pref, n_pref, extra]
  end
";

const TEXT_STORE_SCRIPT: &str = r##"a = Article.create!(title: "t", body: "long enough body", prefs: { tags: ["a"], n: 1 }, new: "x")
a = Article.find(a.id)
got = [a.add_tag("b"), a.changed.sort]
raise "changed: #{got.inspect}" unless got == [[["a", "b"], 2, ["b"]], ["extra", "prefs"]]
a.save!
b = Article.find(a.id)
got = [b.tags_pref, b.n_pref, b.prefs[:n], b.extra, Article.new.n_pref, b.new, b.late[:new]]
raise "saved: #{got.inspect}" unless got == [["a", "b"], 2, 2, ["b"], nil, "x", "x"]
"##;

/// `store :col, accessors: […], coder: JSON` over a text column, the form of Rails' own guide, and the app's code on its Hash.
#[test]
fn a_store_over_a_text_column_declares_its_accessors() {
    super::emit_and_run::real_blog()
        .edit("db/schema.rb", "t.string \"title\"", "t.string \"title\"\n    t.text \"prefs\"\n    t.text \"late\"\n    t.text \"extra\"")
        .edit(
            "app/models/article.rb",
            "  validates :title, presence: true\n",
            &format!("  validates :title, presence: true\n{TEXT_STORE_MODEL}"),
        )
        .run_ruby(TEXT_STORE_SCRIPT)
        .assert_passes();
}

#[test]
fn a_store_over_a_text_column_answers_the_same_on_rails() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r#"require {helper:?}
unless RailsOracle.available?("activerecord", sqlite3: ">= 2.9")
  warn "skipping the store oracle: #{{RailsOracle.label}} needs activerecord and sqlite3"
  exit 77
end
RailsOracle.activate("activerecord", sqlite3: ">= 2.9")
require "active_record"
ActiveRecord::Base.establish_connection(adapter: "sqlite3", database: ":memory:")
ActiveRecord::Schema.verbose = false
ActiveRecord::Schema.define {{ create_table(:articles) {{ |t| t.string :title; t.text :body; t.text :prefs; t.text :late; t.text :extra }} }}
class Article < ActiveRecord::Base
{TEXT_STORE_MODEL}end
{TEXT_STORE_SCRIPT}"#
    );
    let Some(out) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script])) else {
        return;
    };
    if out.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&out.stderr).trim());
        return;
    }
    assert!(out.status.success(), "stderr:\n{}", String::from_utf8_lossy(&out.stderr));
}
