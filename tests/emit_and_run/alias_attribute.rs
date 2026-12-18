//! `alias_attribute :new, :column`. The expected values are ActiveRecord 8.1.4's answers (sqlite3, the same schema
//! and model).

use roundhouse::project::BuildTarget;

fn widgets(model: &str) -> super::emit_and_run::Overlay {
    super::emit_and_run::empty_app()
        .write("db/schema.rb", &schema(""))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n")
        .write("app/models/widget.rb", model)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
}

/// The overlay's schema, with `extra` (a String column's name, or none) on `widgets`.
fn schema(extra: &str) -> String {
    let extra = if extra.is_empty() { String::new() } else { format!("    t.string \"{extra}\"\n") };
    format!(
        "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table \"owners\", force: :cascade do |t|\n    t.string \"label\"\n    t.string \"name\"\n  end\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"title\"\n    t.integer \"qty\"\n    t.integer \"owner_id\"\n    t.string \"encrypted_password\", default: \"\", null: false\n{extra}  end\nend\n"
    )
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
/// put in its place. A String names one there as a Symbol does, except `returning:`'s, which is SQL. The same name on
/// another model's call is that model's column.
#[test]
fn an_alias_in_an_upserts_options_is_an_error() {
    for call in [
        "upsert_all([{ name: \"a\" }], update_only: [:name])",
        "insert({ name: \"a\" }, unique_by: :name)",
        "upsert_all([{ name: \"a\" }], update_only: \"name\")",
        "insert({ name: \"a\" }, unique_by: \"name\")",
    ] {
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

/// An alias named in a query on a receiver whose model isn't known is reported: its column can't be put in its place.
#[test]
fn an_alias_on_an_unknown_receiver_is_an_error() {
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def self.by(rel)\n    rel.where(name: \"b\")\n  end\nend\n")
        .check_errors();
    assert!(matches!(errors.as_slice(), [e] if e.contains("alias_attribute not supported")), "{errors:#?}");
}

/// An indexer by a String key on such a receiver stays reported: a strict target's `[]` and every target's `[]=`
/// dispatch on the Symbol, so the String would match no column.
#[test]
fn a_string_keyed_indexer_on_an_unknown_receiver_is_an_error() {
    let errors = widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  include TitleWriter\nend\n")
        .write("app/models/concerns/title_writer.rb", "module TitleWriter\n  extend ActiveSupport::Concern\n\n  def rename(value)\n    self[\"name\"] = value\n  end\nend\n")
        .check_errors();
    assert!(errors.iter().any(|e| e.contains("alias_attribute not supported")), "{errors:#?}");
}

/// A record's `[]` resolves the alias itself, as Rails' `attribute_aliases` does: in a concern's method, which runs on
/// whichever model includes it, and in a base class's, which runs on a subclass: each reads and writes `title`
/// (ActiveRecord 8.1.4.1 answers the same).
#[test]
fn a_record_s_indexer_resolves_its_alias_whatever_the_caller_knew() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  include TitleReader\nend\n")
        .write("app/models/concerns/title_reader.rb", "module TitleReader\n  extend ActiveSupport::Concern\n\n  def nm\n    self[:name]\n  end\nend\n")
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\n\n  def label\n    self[:name]\n  end\n\n  def relabel(value)\n    self[:name] = value\n  end\n\nend\n")
        .run_ruby(
            r##"Widget.create!(title: "b")
w = Widget.first
got = [w.nm, w.label]
w.relabel("c")
got << w.title
raise "aliases: #{got.inspect}" unless got == ["b", "b", "c"]
"##,
        )
        .assert_passes();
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

/// The declarations left unexpanded stay errors: an alias of a name that isn't a column, an alias that is one, and an
/// abstract class's.
#[test]
fn an_unexpanded_alias_attribute_stays_an_error() {
    for model in [
        "class Widget < ApplicationRecord\n  alias_attribute :name, :nickname\nend\n",
        "class Widget < ApplicationRecord\n  alias_attribute :title, :encrypted_password\nend\n",
    ] {
        let errors = widgets(model).check_errors();
        assert!(errors.iter().any(|e| e.contains("`alias_attribute` in the body of `Widget` is not modelled")), "{model}\n{errors:#?}");
    }
    // An abstract class's, with no table to read the column from or one it names: its subclass's `uniqueness:` would
    // read only the subclass's own declarations, where ActiveRecord 8.1 queries `title`.
    for table_name in ["", "  self.table_name = \"widgets\"\n"] {
        let errors = widgets("class Widget < TitledRecord\n  validates :name, uniqueness: true\nend\n")
            .write(
                "app/models/titled_record.rb",
                &format!("class TitledRecord < ApplicationRecord\n  self.abstract_class = true\n{table_name}  alias_attribute :name, :title\nend\n"),
            )
            .check_errors();
        assert!(errors.iter().any(|e| e.contains("`alias_attribute` in the body of `TitledRecord` is not modelled")), "{errors:#?}");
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
blank = Widget.new(name: "")
got = [blank[:title], blank.title?, blank.name?]
raise "predicate: #{got.inspect}" unless got == ["", true, true]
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

/// A subclass inherits its parent's aliases: `uniqueness:` on one queries the aliased column, on an STI subclass and on
/// a subclass of a table without a `type` column alike. (Its validations run from the parent's body, which declares
/// the alias; an abstract parent's alias is reported, below.)
#[test]
fn uniqueness_of_an_inherited_alias_queries_its_column() {
    for column in ["type", ""] {
        widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\nend\n")
            .write("db/schema.rb", &schema(column))
            .write("app/models/special_widget.rb", "class SpecialWidget < Widget\n  validates :name, uniqueness: true\nend\n")
            .run_ruby(
                "SpecialWidget.create!(title: \"a\")\nw = SpecialWidget.new(title: \"a\")\ngot = [w.valid?, w.errors.to_a]\nraise \"subclass: #{got.inspect}\" unless got == [false, [\"Name has already been taken\"]]\n",
            )
            .assert_passes();
    }
}

/// An alias declared twice splits as Rails 8.1 splits it: its methods are the first declaration's, and a query or
/// `uniqueness:` names the last one's column (`attribute_aliases`). `has_secure_password` reads and writes its digest
/// through the methods, so the first's.
#[test]
fn a_redeclared_alias_reads_the_first_column_and_queries_the_last() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :name, :label
  validates :name, uniqueness: true

  def self.report
    [where(name: "m").pluck(:title), order(:name).pluck(:name), find_by(title: "t")[:name]]
  end
end
"##,
    )
    .write("db/schema.rb", &schema("label"))
    .run_ruby(
        r##"x = Widget.new(name: "n")
a = [x.title, x.label, x.name]
x.save!
Widget.create!(title: "t", label: "m")
y = Widget.new(title: "m")
z = Widget.new(title: "n")
got = [a, Widget.report, y.valid?, y.errors.to_a, z.valid?]
raise "split: #{got.inspect}" unless got == [["n", nil, "n"], [["t"], [nil, "m"], "m"], false, ["Name has already been taken"], true]
"##,
    )
    .assert_passes();
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :password_digest, :encrypted_password\n  alias_attribute :password_digest, :label\n  has_secure_password validations: false\nend\n",
    )
    .write("db/schema.rb", &schema("label"))
    .run_ruby(
        "Widget.create!(title: \"b\", password: \"secret\")\nr = Widget.find_by(title: \"b\")\ngot = [!!r.authenticate(\"secret\"), r.encrypted_password.start_with?(\"$2\"), r.label]\nraise \"digest: #{got.inspect}\" unless got == [true, true, nil]\n",
    )
    .assert_passes();
}

/// A column call's Array argument lists names as its arguments do, and Rails flattens it into them: a Symbol or String
/// names the attribute (a String in `order` is SQL), and a Hash's keys do. On the model's implicit receiver, its
/// constant and a chain, as `pluck`, `pick`, `select`, `group` and `order` alike.
#[test]
fn an_alias_in_an_array_names_its_column() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :amount, :qty

  def self.report
    [order([:name]).map(&:title), order([{ name: :desc }]).map(&:title), order(:id).reorder([:name]).map(&:title)]
  end

  def self.listed
    [pluck([:name, :amount]).sort, pluck(["name"]).sort, pick([:name]), select([:name]).map(&:title).sort, group([:name]).count]
  end

  def self.chained
    [Widget.all.pluck([:name]).sort, Widget.order(:id).pluck(:qty, [:name]), Widget.order(:id).pick([:name, :amount]),
     Widget.pluck([:title]).sort, Widget.order(:id).pick([:title]), Widget.select([:title]).map(&:title).sort, Widget.group([:title]).count]
  end
end
"##,
    )
    .run_ruby(
        r##"Widget.create!(name: "b", amount: 2)
Widget.create!(name: "a", amount: 1)
got = [Widget.report, Widget.listed, Widget.chained]
want = [[["a", "b"], ["b", "a"], ["a", "b"]], [[["a", 1], ["b", 2]], ["a", "b"], "b", ["a", "b"], { "a" => 1, "b" => 1 }],
  [["a", "b"], [[2, "b"], [1, "a"]], ["b", 2], ["a", "b"], "b", ["a", "b"], { "a" => 1, "b" => 1 }]]
raise "lists: #{got.inspect}" unless got == want
"##,
    )
    .assert_passes();
}

/// The same lists of a model's own columns, in an app without an alias.
#[test]
fn a_column_in_an_array_is_listed_as_an_argument() {
    widgets(
        "class Widget < ApplicationRecord\n  def self.listed\n    [pluck([:title]).sort, Widget.all.pluck([:title]).sort, Widget.order(:id).pluck([:title, :qty]), Widget.order(:id).pick([:title]), select([:title]).map(&:title).sort, group([:title]).count]\n  end\nend\n",
    )
    .run_ruby(
        r##"Widget.create!(title: "b", qty: 2)
Widget.create!(title: "a", qty: 1)
got = Widget.listed
raise "lists: #{got.inspect}" unless got == [["a", "b"], ["a", "b"], [["b", 2], ["a", 1]], "b", ["a", "b"], { "a" => 1, "b" => 1 }]
"##,
    )
    .assert_passes();
}

/// A Hash the model's own method answers is no relation, though the method is named like a link of one (`group`): its
/// key stays.
#[test]
fn a_hash_from_a_method_named_like_a_relation_keeps_its_key() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def group\n    { name: \"g\" }\n  end\n\n  def group_name\n    group[:name]\n  end\nend\n")
        .run_ruby("got = Widget.new(title: \"t\").group_name\nraise \"group: #{got.inspect}\" unless got == \"g\"\n")
        .assert_passes();
}

/// The password-reset token reads the digest as its finders do, through the alias, which reads the stored column past
/// a reader the model writes for it (Rails: `password_salt` reads `public_send(:password_digest)` on both sides).
#[test]
fn a_password_reset_token_reads_the_digest_as_its_finders_do() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :password_digest, :encrypted_password\n  has_secure_password\n\n  def encrypted_password\n    super.tr(\"A-Za-z\", \"B-ZAb-za\")\n  end\nend\n",
    )
    .run_ruby(
        r##"w = Widget.create!(title: "t", password: "secret")
token = w.password_reset_token
got = [Widget.find_by_password_reset_token(token)&.id == w.id, Widget.find_by_password_reset_token!(token).id == w.id, !!Widget.find(w.id).authenticate("secret")]
raise "token: #{got.inspect}" unless got == [true, true, true]
"##,
    )
    .assert_passes();
}

/// A column's `?` asks what the model's own reader answers, as Rails' `query_attribute` does (`public_send`), and so
/// does its alias's: present text, but a zero number is false.
#[test]
fn a_columns_predicate_asks_the_models_own_reader() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :amount, :qty\n\n  def title\n    \"decorated\"\n  end\n\n  def qty\n    0\n  end\n\n  def report\n    [self[:title], title?, self[:qty], qty?, amount?]\n  end\nend\n",
    )
    .run_ruby(
        "got = Widget.new(title: \"\", qty: 5).report\nraise \"predicate: #{got.inspect}\" unless got == [\"\", true, 5, false, false]\n",
    )
    .assert_passes();
}

/// A reader written over several statements is asked as a one-line one is, and once per `?`, as `query_attribute`
/// reads it into one value (ActiveRecord 8.1).
#[test]
fn a_columns_predicate_reads_a_multi_statement_reader_once() {
    widgets(
        r##"class Widget < ApplicationRecord
  alias_attribute :name, :title
  alias_attribute :amount, :qty

  def title
    @title_reads = title_reads + 1
    self[:title] || "untitled"
  end

  def qty
    @qty_reads = qty_reads + 1
    read_attribute(:qty)
  end

  def title_reads
    @title_reads || 0
  end

  def qty_reads
    @qty_reads || 0
  end
end
"##,
    )
    .run_ruby(
        r##"w = Widget.new(title: "", qty: 5)
e = Widget.new
got = [w.title?, w.name?, w.title_reads, w.qty?, w.amount?, w.qty_reads, e.title?, e.title_reads, e.qty?, e.amount?, e.qty_reads]
raise "predicate: #{got.inspect}" unless got == [false, false, 2, true, true, 2, true, 1, false, false, 2]
"##,
    )
    .assert_passes();
}

/// A reader that may answer text or `false` has no one cast for its answer, so its column's `?` keeps the stored
/// value's: `false` is no blank text, nor text a zero (ActiveRecord 8.1).
#[test]
fn a_columns_predicate_of_a_mixed_reader_reads_the_stored_value() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def title\n    self[:title] || false\n  end\nend\n")
        .run_ruby(
            r##"values = [nil, "", "x"]
got = [values.map { |v| Widget.new(title: v).title? }, values.map { |v| Widget.new(title: v).name? }]
raise "predicate: #{got.inspect}" unless got == [[false, false, true], [false, false, true]]
"##,
        )
        .assert_passes();
}

/// A reader's text of whitespace alone is blank to its column's `?`, as `query_attribute`'s `blank?` reads it: Unicode
/// whitespace counts, a zero-width space doesn't (ActiveRecord 8.1).
#[test]
fn a_columns_predicate_of_a_readers_whitespace_is_false() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def title\n    self[:title] || \"untitled\"\n  end\nend\n")
        .run_ruby(
            r##"values = [" ", "\u3000", "\u00A0", "\u200B", "", "x", nil, " \t\n"]
got = [values.map { |v| Widget.new(title: v).title? }, values.map { |v| Widget.new(title: v).name? }]
want = [false, false, false, true, false, true, true, false]
raise "predicate: #{got.inspect}" unless got == [want, want]
"##,
        )
        .assert_passes();
}

/// A reader of the column's ivar answers what the uncast writer stored there, which its column's `?` reads as text, as
/// `allow_blank:` does. (In Rails `@title` isn't the attribute, so the reader answers "untitled": the predicates agree,
/// the reader's own answer doesn't; ActiveRecord 8.1.)
#[test]
fn a_columns_predicate_of_a_readers_uncast_value_reads_it_as_text() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def title\n    @title || \"untitled\"\n  end\nend\n")
        .run_ruby(
            r##"got = [5, 0, false, [], 1.5, nil].map { |v| w = Widget.new; w.title = v; [w.title?, w.name?] }
raise "predicate: #{got.inspect}" unless got == [[true, true]] * 6
"##,
        )
        .assert_passes();
}

/// A model's own method of a listed name receives its Array as written: Ruby calls it, not the query (a class method
/// on the model's constant or implicit receiver, an instance method on the record's).
#[test]
fn a_models_own_list_method_receives_its_array() {
    widgets(
        "class Widget < ApplicationRecord\n  def self.pluck(cols)\n    cols\n  end\n\n  def self.report\n    [Widget.pluck([:a]), pluck([:b]), new.first_of]\n  end\n\n  def pick(list)\n    list.first\n  end\n\n  def first_of\n    pick([:a, :b])\n  end\nend\n",
    )
    .run_ruby("got = Widget.report\nraise \"own: #{got.inspect}\" unless got == [[:a], [:b], :a]\n")
    .assert_passes();
}

/// A model's own instance method of a listed name receives the alias as written on its implicit receiver, Array or
/// not; the model's constant calls the query, which names the column (ActiveRecord 8.1).
#[test]
fn a_models_own_instance_list_method_receives_the_alias_as_written() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def pick(list)\n    list\n  end\n\n  def picked\n    [pick([:name, :qty]), pick(:name)]\n  end\n\n  def self.report\n    [new.picked, Widget.pick([:name]), Widget.pick(:name), Widget.order(:id).pick([:name, :qty])]\n  end\nend\n",
    )
    .run_ruby(
        "Widget.create!(title: \"b\", qty: 2)\nWidget.create!(title: \"a\", qty: 1)\ngot = Widget.report\nraise \"own: #{got.inspect}\" unless got == [[[:name, :qty], :name], \"b\", \"b\", [\"b\", 2]]\n",
    )
    .assert_passes();
}

/// An association's scope lists its target's columns in an Array as a body does: `select` loads only those, by the
/// alias or the column (ActiveRecord 8.1).
#[test]
fn an_association_scopes_column_list_is_listed_as_arguments() {
    widgets("class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  belongs_to :owner, optional: true\nend\n")
        .write(
            "app/models/owner.rb",
            "class Owner < ApplicationRecord\n  has_many :widgets, -> { select([:id, :name, :owner_id]).order([:name]) }\n  has_many :plain_widgets, -> { select([:id, :title, :owner_id]).order([:title]) }, class_name: \"Widget\"\nend\n",
        )
        .run_ruby(
            r##"o = Owner.create!(label: "o")
Widget.create!(title: "b", qty: 2, owner_id: o.id)
Widget.create!(title: "a", qty: 1, owner_id: o.id)
o = Owner.find(o.id)
got = [o.widgets.map(&:title), o.plain_widgets.map(&:title), o.widgets.map { |w| w.has_attribute?(:qty) }]
raise "scope: #{got.inspect}" unless got == [["a", "b"], ["a", "b"], [false, false]]
"##,
        )
        .assert_passes();
}

/// A class method's implicit receiver and `self` are the class, so a call there is the query, which names the column,
/// though the model writes an instance method of that name; an instance method's reaches that method, which receives
/// the alias as written (ActiveRecord 8.1).
#[test]
fn a_class_methods_query_names_the_column_past_an_instance_method_of_its_name() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def order(arg)\n    arg\n  end\n\n  def pick(list)\n    list\n  end\n\n  def own\n    [order(:name), pick([:name, :qty])]\n  end\n\n  def self.report\n    [order(:name).map(&:title), self.order(name: :desc).map(&:title), pick([:name, :qty]), new.own]\n  end\nend\n",
    )
    .run_ruby(
        "Widget.create!(title: \"b\", qty: 2)\nWidget.create!(title: \"a\", qty: 1)\ngot = Widget.report\nraise \"side: #{got.inspect}\" unless got == [[\"a\", \"b\"], [\"b\", \"a\"], [\"b\", 2], [:name, [:name, :qty]]]\n",
    )
    .assert_passes();
}

/// A record's call of a listed name reaches the model's own instance method, which receives the alias as written; a
/// relation's and its class's (`w.class`) are the query (ActiveRecord 8.1).
#[test]
fn a_records_own_list_method_receives_the_alias_as_written() {
    let model = "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def pick(list)\n    list\n  end\n\n  def self.report\n    w = Widget.new\n    [Widget.new.pick(:name), w.pick([:name, :qty]), find_by(title: \"b\").pick(:name), Widget.order(:id).pick(:name), w.class.pick(:name)]\n  end\nend\n";
    widgets(model)
        .run_ruby(
            "Widget.create!(title: \"b\", qty: 2)\ngot = Widget.report\nraise \"record: #{got.inspect}\" unless got == [:name, [:name, :qty], :name, \"b\", \"b\"]\n",
        )
        .assert_passes();
    // `check`, which no lowering has proved the receivers for, finds them records too.
    let errors = widgets(model).check_errors();
    assert!(errors.is_empty(), "{errors:#?}");
}

/// A record's class (`w.class`), held in a local or not, and a parameter the model's constant is passed to are the
/// model's class: a list call on one is the query, which names the column and lists an Array's names as arguments,
/// though the model writes an instance method of that name (ActiveRecord 8.1).
#[test]
fn a_records_class_calls_the_query_past_an_instance_method_of_its_name() {
    widgets(
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def pick(list)\n    list\n  end\n\n  def self.picked(klass)\n    [klass.pick(:name), klass.pick([:name, :qty])]\n  end\n\n  def self.report\n    w = Widget.new\n    k = w.class\n    [k.pick(:name), w.class.pick([:name, :qty]), k.pick([:name, :qty]), picked(Widget)]\n  end\nend\n",
    )
    .run_ruby(
        "Widget.create!(title: \"b\", qty: 2)\ngot = Widget.report\nraise \"class: #{got.inspect}\" unless got == [\"b\", [\"b\", 2], [\"b\", 2], [\"b\", [\"b\", 2]]]\n",
    )
    .assert_passes();
}

/// A receiver typed as the model that is proved neither a record nor its class may reach the model's own instance
/// method, which gets the alias as written (`either(w)` answers `:name` in ActiveRecord 8.1), or the query, which reads
/// the column (`either(w.class)` answers `"b"`), so a list call naming an alias on it is an error. So is one on the
/// implicit receiver of a body whose side isn't followed, as a scope's (a query there: `sorted` orders by `title`), and
/// one on a local that may hold a record or a relation (`report(true)` answers `:name`, `report(false)` `"b"`).
#[test]
fn a_list_call_on_a_receiver_of_either_side_is_an_error() {
    for model in [
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def pick(list)\n    list\n  end\n\n  def self.either(x)\n    x.pick(:name)\n  end\n\n  def self.report\n    either(Widget.new)\n  end\nend\n",
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n  scope :sorted, -> { order(:name) }\n\n  def order(arg)\n    arg\n  end\nend\n",
        "class Widget < ApplicationRecord\n  alias_attribute :name, :title\n\n  def pick(list)\n    list\n  end\n\n  def self.report(flag)\n    x = flag ? Widget.new : Widget.order(:id)\n    x.pick(:name)\n  end\nend\n",
    ] {
        let reported = |errors: &[String]| errors.iter().any(|e| e.contains("may be its model's class or a record of it"));
        let errors = widgets(model).check_errors();
        assert!(reported(&errors), "{model}\n{errors:#?}");
        let (_tree, emitted) = widgets(model).emit(BuildTarget::Ruby);
        assert!(reported(&emitted), "{model}\n{emitted:#?}");
    }
}
