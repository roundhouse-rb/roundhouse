//! `sum(:col)` / `sum("col")` of an integer or bigint column is an Integer,
//! on a model class, on a relation, and on an association alike, as Rails'
//! Calculations cast it through the column type: the analyzer types it from
//! the schema and the lowering calls `sum_integer` there, while float columns
//! and SQL expressions keep Float. The expected values are ActiveRecord
//! 8.1.4's answers. The Spinel twin stays ignored until it has been run
//! against a working Spinel toolchain.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/orchard.rb", r##"class Orchard < ApplicationRecord
  has_many :trees

  def total_fruit
    trees.sum(:fruit)
  end

  def total_weight
    trees.sum(:weight)
  end
end
"##)
        .write("app/models/tree.rb", r##"class Tree < ApplicationRecord
  belongs_to :orchard

  def self.total_fruit
    Tree.sum(:fruit)
  end
end
"##)
        .write("app/controllers/application_controller.rb", r##"class ApplicationController < ActionController::Base
end
"##)
        .write("app/controllers/stats_controller.rb", r##"class StatsController < ApplicationController
  def show
    @fruit = Tree.sum(:fruit)
    @bytes = Tree.sum(:total_bytes)
    @weight = Tree.sum(:weight)
  end
end
"##)
        .write("app/views/stats/show.html.erb", r##"<%= @fruit %> / <%= number_to_human_size(@bytes) %> / <%= @weight %>
"##)
        .write("app/models/probe.rb", r##"module Probe
  def self.check(label, ok)
    raise "#{label} differs from Rails" unless ok
  end

  def self.run
    # Empty table: Rails answers 0 (Integer) for integer/bigint, 0.0 (Float) for float.
    empty_fruit = Tree.sum(:fruit)
    empty_bytes = Tree.sum(:total_bytes)
    empty_weight = Tree.sum(:weight)
    check("empty integer sum", empty_fruit == 0 && empty_fruit.is_a?(Integer))
    check("empty bigint sum", empty_bytes == 0 && empty_bytes.is_a?(Integer))
    check("empty float sum", empty_weight == 0.0 && empty_weight.is_a?(Float))
    none_fruit = Tree.none.sum(:fruit)
    check("none integer sum", none_fruit == 0 && none_fruit.is_a?(Integer))

    o = Orchard.create!(name: "east")
    # Empty association: sum_symbol rewrite must match Relation#sum types.
    empty_assoc_fruit = o.total_fruit
    empty_assoc_weight = o.total_weight
    check("empty assoc integer sum", empty_assoc_fruit == 0 && empty_assoc_fruit.is_a?(Integer))
    check("empty assoc float sum", empty_assoc_weight == 0.0 && empty_assoc_weight.is_a?(Float))
    # Empty non-ASCII integer column: Symbol, bare String, and quoted String all stay Integer.
    check("empty non-ascii sym sum", Tree.sum(:récolte) == 0 && Tree.sum(:récolte).is_a?(Integer))
    check("empty non-ascii str sum", Tree.sum("récolte") == 0 && Tree.sum("récolte").is_a?(Integer))
    check("empty non-ascii quoted sum", Tree.sum("\"récolte\"") == 0 && Tree.sum("\"récolte\"").is_a?(Integer))

    Tree.create!(orchard: o, kind: "pear", fruit: 30, total_bytes: 2048, weight: 1.5, récolte: 7, a: 1.2, b: 2.3)
    Tree.create!(orchard: o, kind: "apple", fruit: 12, total_bytes: 1024, weight: 2.0, récolte: 5, a: 0.0, b: 0.0)
    Tree.create!(orchard: o, kind: "apple", fruit: 20, total_bytes: 512, weight: 0.5, récolte: 3, a: 0.0, b: 0.0)
    # Rails: 62, Integer
    total = Tree.sum(:fruit)
    check("relation sum", total == 62 && total.is_a?(Integer))
    check("model method class sum", Tree.total_fruit == 62 && Tree.total_fruit.is_a?(Integer))
    check("string column sum", Tree.sum("fruit") == 62 && Tree.sum("fruit").is_a?(Integer))
    check("non-ascii sym sum", Tree.sum(:récolte) == 15 && Tree.sum(:récolte).is_a?(Integer))
    check("non-ascii str sum", Tree.sum("récolte") == 15 && Tree.sum("récolte").is_a?(Integer))
    check("non-ascii quoted sum", Tree.sum("\"récolte\"") == 15 && Tree.sum("\"récolte\"").is_a?(Integer))
    # Unquoted `a+b` is SQL addition (Float).
    expr_plus = Tree.sum("a+b")
    check("unquoted sql addition stays float", (expr_plus - 3.5).abs < 0.001 && expr_plus.is_a?(Float) && !expr_plus.nan?)
    qualified = Tree.sum("trees.fruit")
    quoted = Tree.sum("\"trees\".\"fruit\"")
    check("qualified integer sum", qualified == 62 && qualified.even?)
    check("quoted integer sum", quoted == 62 && quoted.even?)
    expr_sum = Tree.sum("fruit * 2")
    check("sql expression sum stays float", expr_sum == 124.0 && expr_sum.is_a?(Float) && !expr_sum.nan?)
    # Rails: 3584, Integer (bigint)
    bytes = Tree.sum(:total_bytes)
    check("bigint sum", bytes == 3584 && bytes.is_a?(Integer))
    # Rails: 4.0, Float
    weight = Tree.sum(:weight)
    check("float sum", weight == 4.0 && weight.is_a?(Float))
    check("assoc float sum", o.total_weight == 4.0 && o.total_weight.is_a?(Float))
    # Rails: 32, Integer
    apples = o.trees.where(kind: "apple").sum(:fruit)
    check("association sum", apples == 32 && apples.is_a?(Integer))
    # Rails: "62 fruit"
    check("interpolated", "#{total} fruit" == "62 fruit")
    # 64-bit SQLite sum past 2^31.
    big = Orchard.create!(name: "giant")
    Tree.create!(orchard: big, kind: "oak", fruit: 1_500_000_000, total_bytes: 0, weight: 1.0, récolte: 0)
    Tree.create!(orchard: big, kind: "oak", fruit: 1_500_000_000, total_bytes: 0, weight: 1.0, récolte: 0)
    big_sum = Tree.where(orchard_id: big.id).sum(:fruit)
    check("64-bit integer sum", big_sum == 3_000_000_000 && big_sum.is_a?(Integer))
    Db.query_cache_begin
    cached1 = Tree.where(orchard_id: big.id).sum(:fruit)
    cached2 = Tree.where(orchard_id: big.id).sum(:fruit)
    Db.query_cache_end
    check("64-bit cached integer sum 1", cached1 == 3_000_000_000 && cached1.is_a?(Integer))
    check("64-bit cached integer sum 2", cached2 == 3_000_000_000 && cached2.is_a?(Integer))
  end
end
"##)
        .write("db/schema.rb", r##"ActiveRecord::Schema.define do
  create_table "orchards", force: :cascade do |t|
    t.string "name"
  end
  create_table "trees", force: :cascade do |t|
    t.integer "orchard_id"
    t.string "kind"
    t.integer "fruit"
    t.bigint "total_bytes", default: 0, null: false
    t.float "weight", default: 0.0, null: false
    t.integer "récolte", default: 0, null: false
    t.float "a", default: 0.0, null: false
    t.float "b", default: 0.0, null: false
  end
end
"##)
}

const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

const RUNTIME_EDGE_SCRIPT: &str = r#"Db.exec('CREATE TABLE weird ("a" REAL, "b" REAL, "a+b" INTEGER, "café" INTEGER, "' + "\u00A0" + 'café" REAL)')
Db.exec('INSERT INTO weird VALUES (1.2, 2.3, 9, 4, 2.5)')
weird_model = Class.new(ActiveRecord::Base) do
  def self.table_name; "weird"; end
  def self.schema_columns; [:a, :b, :"a+b", :"café", :"\u00A0café"]; end
  def self.schema_column_types; { a: :float, b: :float, :"a+b" => :integer, :"café" => :integer, :"\u00A0café" => :float }; end
end
rel = ActiveRecord::Relation.new(weird_model)
sum_expr = rel.sum("a+b")
sum_quoted = rel.sum_integer('"a+b"')
sum_cafe = rel.sum_integer("café")
sum_nbsp = rel.sum("\u00A0café")
Probe.check("runtime unquoted a+b is float 3.5", (sum_expr - 3.5).abs < 0.001 && sum_expr.is_a?(Float))
Probe.check("runtime quoted a+b is integer 9", sum_quoted == 9 && sum_quoted.is_a?(Integer))
Probe.check("runtime cafe is integer 4", sum_cafe == 4 && sum_cafe.is_a?(Integer))
Probe.check("runtime leading nbsp cafe is float 2.5", (sum_nbsp - 2.5).abs < 0.001 && sum_nbsp.is_a?(Float))
puts "edge probe passed"
"#;

#[test]
fn the_sum_of_an_integer_column_is_an_integer() {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "check refused Model.sum(:col):\n{}", errors.join("\n"));

    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
fn analyzer_and_runtime_distinguish_sql_expressions_and_non_ascii_whitespace() {
    let check_app = || {
        emit_and_run::empty_app()
            .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
            .write("app/models/weird.rb", "class Weird < ApplicationRecord\n  def self.probe\n    expr = Weird.sum(\"a+b\")\n    quoted = Weird.sum(\"\\\"a+b\\\"\")\n    cafe = Weird.sum(\"café\")\n    nbsp = Weird.sum(\"\u{00A0}café\")\n    [!expr.nan?, quoted.even?, cafe.even?, !nbsp.nan?]\n  end\nend\n")
            .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"weirds\" do |t|\n    t.float \"a\"\n    t.float \"b\"\n    t.integer \"a+b\"\n    t.integer \"café\"\n    t.float \"\u{00A0}café\"\n  end\nend\n")
    };
    let errors = check_app().check_errors();
    assert!(errors.is_empty(), "analyzer misclassified expression or U+00A0 column:\n{}", errors.join("\n"));

    let (emitted, emit_errors) = check_app().emit(roundhouse::project::BuildTarget::Ruby);
    assert!(emit_errors.is_empty(), "emit failed:\n{}", emit_errors.join("\n"));
    let weird_rb = std::fs::read_to_string(emitted.join("app/models/weird.rb")).expect("weird.rb");
    assert!(weird_rb.contains(r#"Weird.sum("a+b")"#), "unquoted SQL addition must stay sum:\n{weird_rb}");
    assert!(weird_rb.contains(r#"Weird.sum_integer("\"a+b\"")"#), "quoted integer column must lower to sum_integer:\n{weird_rb}");
    assert!(weird_rb.contains(r#"Weird.sum_integer("café")"#), "non-ASCII integer column must lower to sum_integer:\n{weird_rb}");
    assert!(weird_rb.contains(r#"Weird.sum("\u{a0}café")"#), "U+00A0-prefixed float column must stay sum:\n{weird_rb}");

    let run = app().run_ruby(RUNTIME_EDGE_SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("edge probe passed"), "{}", run.stdout);
}

#[test]
fn float_association_sum_emits_to_typescript_and_captures_initializer() {
    let ts_app = emit_and_run::empty_app()
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/orchard.rb", "class Orchard < ApplicationRecord\n  has_many :trees\n  def total_weight\n    trees.sum(:weight)\n  end\n  def mutating_sum\n    xs = [1, 2]\n    xs.sum(xs.length) { |x| xs.pop; x }\n  end\nend\n")
        .write("app/models/tree.rb", "class Tree < ApplicationRecord\n  belongs_to :orchard\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"orchards\" do |t|\n    t.string \"name\"\n  end\n  create_table \"trees\" do |t|\n    t.integer \"orchard_id\"\n    t.float \"weight\"\n  end\nend\n");
    let (emitted, errors) = ts_app.emit(roundhouse::project::BuildTarget::Typescript);
    assert!(errors.is_empty(), "TypeScript emit refused sum with initializer:\n{}", errors.join("\n"));
    let orchard_ts = std::fs::read_to_string(emitted.join("app/models/orchard.ts")).expect("orchard.ts");
    assert!(
        orchard_ts.contains("(__a, __init)") && orchard_ts.contains(".reduce((__s, __x) => __s + __x, __init)"),
        "expected TS sum(init) to capture __init before map:\n{orchard_ts}"
    );
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_sum_of_an_integer_column_is_an_integer_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
