//! `sum(:col)` of an integer or bigint column is an Integer, on a model
//! class, on a relation, and on an association alike, as Rails' Calculations
//! cast it through the column type; float columns and SQL expressions keep
//! Float. The expected values are ActiveRecord 8.1.4's answers.

use super::emit_and_run;

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/models/application_record.rb", r##"class ApplicationRecord < ActiveRecord::Base
  self.abstract_class = true
end
"##)
        .write("app/models/orchard.rb", r##"class Orchard < ApplicationRecord
  has_many :trees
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
    Tree.create!(orchard: o, kind: "pear", fruit: 30, total_bytes: 2048, weight: 1.5)
    Tree.create!(orchard: o, kind: "apple", fruit: 12, total_bytes: 1024, weight: 2.0)
    Tree.create!(orchard: o, kind: "apple", fruit: 20, total_bytes: 512, weight: 0.5)
    # Rails: 62, Integer
    total = Tree.sum(:fruit)
    check("relation sum", total == 62 && total.is_a?(Integer))
    check("model method class sum", Tree.total_fruit == 62 && Tree.total_fruit.is_a?(Integer))
    check("string column sum", Tree.sum("fruit") == 62 && Tree.sum("fruit").is_a?(Integer))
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
    # Rails: 32, Integer
    apples = o.trees.where(kind: "apple").sum(:fruit)
    check("association sum", apples == 32 && apples.is_a?(Integer))
    # Rails: "62 fruit"
    check("interpolated", "#{total} fruit" == "62 fruit")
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
  end
end
"##)
}

const SCRIPT: &str = "Probe.run\nputs \"probe passed\"\n";

#[test]
fn the_sum_of_an_integer_column_is_an_integer() {
    let errors = app().check_errors();
    assert!(errors.is_empty(), "check refused Model.sum(:col):\n{}", errors.join("\n"));

    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn the_sum_of_an_integer_column_is_an_integer_on_spinel() {
    let run = app().run_spinel_with_db(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}
