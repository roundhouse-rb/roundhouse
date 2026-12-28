//! Columns named by a String the program holds; the Spinel twin is `tests/spinel_toolchain/picked_columns.rs`.

use super::{emit_and_run, picked_columns_app};

#[test]
fn a_picked_column_is_read_as_rails_reads_it() {
    picked_columns_app::app().run_test(picked_columns_app::TEST_PATH).assert_passes();
}

/// The chain is not in sight of the call, so the lowering cannot leave it to `group_sum`.
#[test]
fn a_grouped_relation_held_in_a_variable_answers_a_hash() {
    let model = "class Report\n  def self.sum(relation, name)\n    relation.sum(name)\n  end\n  def self.all(name)\n    grouped = Article.group(:title)\n    grouped = grouped.where(\"id > 0\")\n    sum(grouped, name)\n  end\nend\n";
    let run = emit_and_run::real_blog().write("app/models/report.rb", model).run_ruby(
        "Main.connect_default_adapter!\nSchema.statements.each { |sql| Db.exec(sql) }\n\
         [[1, \"a\"], [2, \"b\"], [3, \"a\"]].each { |id, title| Article.create!(id: id, title: title, body: \"a body long enough\") }\n\
         raise Report.all(\"id\").inspect unless Report.all(\"id\") == { \"a\" => 4, \"b\" => 2 }\n\
         raise Report.all(\"length(body)\").inspect unless Report.all(\"length(body)\") == { \"a\" => 36, \"b\" => 18 }\nputs \"grouped passed\"\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("grouped passed"), "{}", run.stdout);
}

#[test]
fn a_grouped_relation_held_in_a_variable_answers_decimals() {
    let schema = std::fs::read_to_string("fixtures/real-blog/db/schema.rb")
        .unwrap()
        .replace("create_table \"articles\", force: :cascade do |t|\n", "create_table \"articles\", force: :cascade do |t|\n    t.decimal \"price\", precision: 10, scale: 2\n");
    assert!(schema.contains("price"));
    let model = "class Report\n  def self.sum(relation, name)\n    relation.sum(name)\n  end\n  def self.all(name)\n    grouped = Article.group(:title)\n    grouped = grouped.where(\"id > 0\")\n    sum(grouped, name)\n  end\nend\n";
    let run = emit_and_run::real_blog().write("db/schema.rb", &schema).write("app/models/report.rb", model).run_ruby(
        "Main.connect_default_adapter!\nSchema.statements.each { |sql| Db.exec(sql) }\n\
         [[1, \"a\"], [2, \"b\"], [3, \"a\"]].each { |id, title| Article.create!(id: id, title: title, body: \"a body long enough\", price: BigDecimal(\"1.25\")) }\n\
         sums = Report.all(\"price\")\n\
         raise sums.inspect unless sums == { \"a\" => BigDecimal(\"2.5\"), \"b\" => BigDecimal(\"1.25\") } && sums[\"a\"].is_a?(BigDecimal)\nputs \"grouped passed\"\n",
    );
    run.assert_passes();
    assert!(run.stdout.contains("grouped passed"), "{}", run.stdout);
}
