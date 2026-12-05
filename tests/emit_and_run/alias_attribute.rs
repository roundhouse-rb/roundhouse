//! `alias_attribute :new, :column`. The expected values are ActiveRecord 8.1.4's answers (sqlite3, the same schema
//! and model).

use roundhouse::project::BuildTarget;

fn widgets(model: &str) -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"owners\", force: :cascade do |t|\n    t.string \"label\"\n    t.string \"name\"\n  end\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n    t.integer \"qty\"\n    t.integer \"owner_id\"\n    t.string \"encrypted_password\", default: \"\", null: false\n  end\nend\n",
        )
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", model)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

#[test]
fn an_alias_reads_and_writes_its_column() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  validates :name, presence: true\nend\n")
        .run_ruby(
            r##"w = Widget.new(name: "a")
got = [w.name, w.title, w.name?, Widget.new(name: nil).valid?, w.valid?]
raise "new: #{got.inspect}" unless got == ["a", "a", true, false, true]
w.name = "b"
raise "write: #{w.title.inspect}" unless w.title == "b"
w.save!
w.update!(name: "c")
raise "update: #{Widget.find(w.id).title.inspect}" unless Widget.find(w.id).title == "c"
"##,
        )
        .assert_passes();
}

/// The alias names its column in a condition, an order, a pluck and an attribute read, on the model's own implicit
/// receiver, its constant and a chain.
#[test]
fn an_alias_names_its_column_in_a_query() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title

  def self.report
    [where(name: "b").count, find_by(name: "b").title, where.not(name: "b").count,
     order(:name).map(&:title), order(name: :desc).map(&:title), pluck(:name).sort,
     find_by(title: "b").read_attribute(:name), find_by(title: "b")[:name],
     Widget.where(name: "a").order(:name).pluck(:name)]
  end
end
"##,
    )
    .run_ruby(
        r##"Widget.create!(name: "b")
Widget.create!(name: "a")
got = Widget.report
raise "report: #{got.inspect}" unless got == [1, "b", 1, ["a", "b"], ["b", "a"], ["a", "b"], "b", "b", ["a"]]
"##,
    )
    .assert_passes();
}

/// The alias names its column in a write that skips the model (`update_all`, `update_counters`, an `insert_all`
/// row), and under a table in a nested condition: the receiver's association's model, or its own. A nested key on a
/// model without that alias is its own column.
#[test]
fn an_alias_names_its_column_in_a_bulk_write_and_a_nested_condition() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :amount, :qty
  belongs_to :owner, optional: true

  def self.report
    where(title: "a").update_all(name: "z")
    update_counters(find_by(title: "b").id, amount: 1)
    insert_all([{ name: "i", amount: 5 }])
    [pluck(:title).sort, find_by(title: "b").qty, find_by(title: "i").qty,
     joins(:owner).where(owners: { tag: "o" }).count, where(widgets: { name: "b" }).count,
     joins(:owner).where(owners: { name: "n" }).count]
  end
end
"##,
    )
    .write("app/models/owner.rb", "class Owner < ApplicationRecord\n  alias_attribute :tag, :label\nend\n")
    .run_ruby(
        r##"o = Owner.create!(label: "o", name: "n")
Widget.create!(name: "a", amount: 1, owner_id: o.id)
Widget.create!(name: "b", amount: 1, owner_id: o.id)
got = Widget.report
raise "report: #{got.inspect}" unless got == [["b", "i", "z"], 2, 5, 2, 1, 2]
"##,
    )
    .assert_passes();
}

/// The alias names its column in the rows of the other inserts and upserts, and as a counter's name.
#[test]
fn an_alias_names_its_column_in_an_insert_an_upsert_and_a_counter() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :amount, :qty

  def self.report
    insert_all!([{ name: "a", amount: 1 }])
    insert({ name: "b", amount: 1 })
    insert!({ name: "c", amount: 1 })
    upsert({ id: find_by(title: "a").id, name: "a2", amount: 1 })
    upsert_all([{ name: "d", amount: 4 }])
    increment_counter(:amount, find_by(title: "b").id)
    decrement_counter(:amount, find_by(title: "c").id, by: 2)
    [order(:id).pluck(:title), order(:id).pluck(:qty)]
  end
end
"##,
    )
    .run_ruby(
        r##"got = Widget.report
raise "report: #{got.inspect}" unless got == [["a2", "b", "c", "d"], [1, 2, -1, 4]]
"##,
    )
    .assert_passes();
}

/// An insert's or upsert's `unique_by:`, `update_only:` or `returning:` naming an alias is reported: its column isn't
/// put in its place. The same name on another model's call is that model's column.
#[test]
fn an_alias_in_an_upserts_options_is_an_error() {
    for call in ["upsert_all([{ name: \"a\" }], update_only: [:name])", "insert({ name: \"a\" }, unique_by: :name)"] {
        let errors = widgets(&format!("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.put\n    {call}\n  end\nend\n"))
            .check_errors();
        assert!(matches!(errors.as_slice(), [e] if e.contains("alias_attribute not supported")), "{call}\n{errors:#?}");
    }
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\nend\n")
        .write("app/models/owner.rb", "class Owner < ApplicationRecord\n  def self.put\n    upsert_all([{ name: \"n\" }], update_only: [:name], unique_by: :name)\n  end\nend\n")
        .check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A String names the attribute as a Symbol does, as a condition's key and as a column argument; `order`'s String is
/// SQL text, but its Hash key is a name.
#[test]
fn an_alias_named_by_a_string_names_its_column() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title

  def self.report
    [where("name" => "b").count, pluck("name").sort, maximum("name"), order("name" => :desc).map(&:title)]
  end
end
"##,
    )
    .run_ruby(
        r##"Widget.create!(name: "b")
Widget.create!(name: "a")
got = Widget.report
raise "report: #{got.inspect}" unless got == [1, ["a", "b"], "b", ["b", "a"]]
"##,
    )
    .assert_passes();
}

/// `uniqueness:` on an alias, scoped by another, queries their columns; the error stays on the alias.
#[test]
fn uniqueness_of_an_alias_queries_its_column() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :amount, :qty
  validates :name, uniqueness: { scope: :amount }

  def self.report
    w = new(name: "a", amount: 2)
    [w.valid?, w.errors.full_messages, new(name: "a", amount: 1).valid?]
  end
end
"##,
    )
    .run_ruby(
        r##"Widget.create!(name: "a", amount: 2)
got = Widget.report
raise "uniqueness: #{got.inspect}" unless got == [false, ["Name has already been taken"], true]
"##,
    )
    .assert_passes();
}

/// An association's scope runs on its target, so it names the target's columns.
#[test]
fn an_association_scope_names_its_targets_column() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  belongs_to :owner, -> { where(tag: \"o\") }, optional: true\nend\n")
        .write("app/models/owner.rb", "class Owner < ApplicationRecord\n  alias_attribute :tag, :label\n  has_many :widgets, -> { order(name: :desc) }\nend\n")
        .run_ruby(
            r##"o = Owner.create!(label: "o")
p = Owner.create!(label: "p")
Widget.create!(name: "a", owner_id: o.id)
Widget.create!(name: "b", owner_id: o.id)
Widget.create!(name: "c", owner_id: p.id)
got = [o.widgets.map(&:title), Widget.find_by(title: "a").owner&.label, Widget.find_by(title: "c").owner]
raise "scopes: #{got.inspect}" unless got == [["b", "a"], "o", nil]
"##,
        )
        .assert_passes();
}

/// A schema whose digest column predates `has_secure_password`: the alias carries the macro to it, declared in a
/// concern's `included do`.
#[test]
fn has_secure_password_keeps_its_digest_in_the_aliased_column() {
    widgets("class Widget < ApplicationRecord\n  include Authenticatable\nend\n")
        .write(
            "app/models/concerns/authenticatable.rb",
            "module Authenticatable\n  extend ActiveSupport::Concern\n\n  included do\n    alias_attribute :password_digest, :encrypted_password\n    has_secure_password validations: false\n  end\nend\n",
        )
        .run_ruby(
            r##"Widget.create!(title: "b", password: "secret")
r = Widget.find_by(title: "b")
got = [!!r.authenticate("secret"), r.authenticate("nope"), r.password_digest.present?, r.encrypted_password == r.password_digest, Widget.new.password_digest.present?]
raise "auth: #{got.inspect}" unless got == [true, false, true, true, false]
"##,
        )
        .assert_passes();
}

/// An alias named on a receiver whose model isn't known is reported: its column can't be put in its place. So is one
/// in a concern's method, which runs on whichever model includes it, and one in a base class's, which runs on a
/// subclass.
#[test]
fn an_alias_on_an_unknown_receiver_is_an_error() {
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.by(rel)\n    rel.where(name: \"b\")\n  end\nend\n")
        .check_errors();
    assert!(matches!(errors.as_slice(), [e] if e.contains("alias_attribute not supported")), "{errors:#?}");
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  include Named\nend\n")
        .write("app/models/concerns/named.rb", "module Named\n  extend ActiveSupport::Concern\n\n  def nm\n    self[:name]\n  end\nend\n")
        .check_errors();
    assert!(matches!(errors.as_slice(), [e] if e.contains("alias_attribute not supported")), "{errors:#?}");
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n\n  def label\n    self[:name]\n  end\nend\n")
        .check_errors();
    assert!(matches!(errors.as_slice(), [e] if e.contains("alias_attribute not supported")), "{errors:#?}");
}

/// A name on a receiver known not to be a model is no attribute: a Hash's key, `params[:name]`, a form's `select`.
#[test]
fn the_aliass_name_elsewhere_is_left_alone() {
    let errors = widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  OPTS = { name: 1 }\n\n  def self.names\n    opts = { name: 2 }\n    [opts[:name], OPTS[:name]]\n  end\nend\n",
    )
    .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
    .write(
        "app/controllers/widgets_controller.rb",
        "class WidgetsController < ApplicationController\n  def index\n    @name = params[:name]\n    @widgets = Widget.where(name: params[:name]).to_a\n  end\nend\n",
    )
    .write("app/views/widgets/index.html.erb", "<%= form_with model: Widget.new do |f| %>\n  <%= f.select :name, [\"a\", \"b\"] %>\n<% end %>\n")
    .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: :index\nend\n")
    .check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// The declarations left unexpanded stay errors: an alias of a name that isn't a column, and an alias that is one.
#[test]
fn an_unexpanded_alias_attribute_stays_an_error() {
    for model in [
        "class Widget < ApplicationRecord\n  alias_attribute :name, :nickname\nend\n",
        "class Widget < ApplicationRecord\n  alias_attribute :title, :encrypted_password\nend\n",
    ] {
        let errors = widgets(model).check_errors();
        assert!(errors.iter().any(|e| e.contains("`alias_attribute` in the body of `Widget` is not modelled")), "{model}\n{errors:#?}");
    }
}

/// A target that builds its SQL while lowering names the column too.
#[test]
fn a_compiled_query_names_the_aliased_column() {
    let (tree, errors) = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.named(n)\n    where(name: n).order(:name).to_a\n  end\nend\n")
        .emit(BuildTarget::Go);
    assert!(errors.is_empty(), "{errors:#?}");
    let model = std::fs::read_dir(tree.join("app/v2"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap_or_default())
        .find(|text| text.contains("func Widget_named"))
        .expect("the widget model");
    let named = &model[model.find("func Widget_named").unwrap()..];
    let named = &named[..named.find("\n}\n").unwrap()];
    assert!(named.contains("title") && !named.contains("\"name\""), "{named}");
}

/// The alias reads and writes the stored column, as Rails' `_read_attribute`/`_write_attribute` do, past a reader and
/// writer the model defines for the column.
#[test]
fn an_alias_reads_and_writes_the_stored_column_past_the_models_own_accessors() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title

  def title
    "decorated #{super}"
  end

  def title=(value)
    super("set:#{value}")
  end
end
"##,
    )
    .run_ruby(
        r##"w = Widget.new(name: "x")
got = [w.name, w.title, w.name.upcase]
raise "read: #{got.inspect}" unless got == ["x", "decorated x", "X"]
w.name = "y"
w.save!
raise "write: #{Widget.find(w.id)[:title].inspect}" unless Widget.find(w.id)[:title] == "y"
"##,
    )
    .assert_passes();
}

/// A model's own class method of a listed name receives the alias as written: Ruby calls it, not the query. A
/// relation's call of that name is `Relation`'s, and names the column.
#[test]
fn a_models_own_class_method_receives_the_alias_as_written() {
    let model = "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.find_by(options)\n    options[:name]\n  end\n\n  def self.lookup\n    find_by(name: \"b\")\n  end\n\n  def self.on_relation\n    all.find_by(name: \"b\")\n  end\nend\n";
    widgets(model).run_ruby("got = Widget.lookup\nraise \"own: #{got.inspect}\" unless got == \"b\"\n").assert_passes();
    // Only the emitted call is checked: a relation's `find_by` reaches the model's own method in the output, where
    // Rails calls `Relation#find_by`, with or without an alias.
    let (tree, errors) = widgets(model).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    let source = std::fs::read_to_string(tree.join("app/models/widget.rb")).unwrap();
    let on_relation = &source[source.find("def self.on_relation").unwrap()..];
    let on_relation = &on_relation[..on_relation.find("\n  end\n").unwrap()];
    assert!(on_relation.contains("title: \"b\"") && !on_relation.contains("name:"), "{on_relation}");
}

/// A subclass of the model, by its constant, names the column its parent's alias stands for: an STI subclass and a
/// subclass of a table without a `type` column alike.
#[test]
fn a_subclass_constant_names_its_parents_aliased_column() {
    for (schema_type, special) in [("    t.string \"type\"\n", 1), ("", 2)] {
        widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\nend\n")
            .write(
                "db/schema.rb",
                &format!("ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n{schema_type}  end\nend\n"),
            )
            .write("app/models/special_widget.rb", "class SpecialWidget < Widget\n  def self.named(n)\n    [SpecialWidget.where(name: n).count, where(name: n).count]\n  end\nend\n")
            .run_ruby(&format!(
                "Widget.create!(title: \"b\")\nSpecialWidget.create!(title: \"b\")\ngot = SpecialWidget.named(\"b\")\nraise \"subclass: #{{got.inspect}}\" unless got == [{special}, {special}]\n"
            ))
            .assert_passes();
    }
}

/// `pluck` answers values, so a call on what it returns is an Array's, not the model's: its argument stays.
#[test]
fn a_call_on_plucked_values_keeps_its_argument() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.report\n    pluck(:title).count(\"name\")\n  end\nend\n")
        .run_ruby("[\"name\", \"title\", \"title\"].each { |t| Widget.create!(title: t) }\ngot = Widget.report\nraise \"pluck: #{got.inspect}\" unless got == 1\n")
        .assert_passes();
}

/// `uniqueness:` on an alias queries its column with the value its reader answers, as Rails' validator reads it.
#[test]
fn uniqueness_of_an_alias_reads_through_its_reader() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  validates :name, uniqueness: true\n\n  def name\n    \"reserved\"\n  end\nend\n",
    )
    .run_ruby(
        "Widget.create!(title: \"reserved\")\nw = Widget.new(title: \"other\")\ngot = [w.valid?, w.errors.to_a]\nraise \"uniqueness: #{got.inspect}\" unless got == [false, [\"Name has already been taken\"]]\n",
    )
    .assert_passes();
}

/// `has_secure_password`'s own validations read the digest in the aliased column.
#[test]
fn has_secure_passwords_validations_read_the_aliased_digest() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :password_digest, :encrypted_password\n  has_secure_password\nend\n")
        .run_ruby(
            "w = Widget.new(password: \"secret\")\nblank = Widget.new\ngot = [w.valid?, w.errors.to_a, blank.valid?, blank.errors.to_a]\nraise \"validations: #{got.inspect}\" unless got == [true, [], false, [\"Password can't be blank\"]]\n",
        )
        .assert_passes();
}
