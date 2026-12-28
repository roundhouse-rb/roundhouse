//! A constant a pass makes for a class stands where the statement it came from ran.
use super::emit_and_run::real_blog;

fn order(body: &str) -> super::emit_and_run::Overlay {
    real_blog()
        .write("lib/shop/types.rb", "module Shop\n  module Types\n    include Dry.Types()\n  end\nend\n")
        .write("lib/shop/order.rb", &format!("module Shop\n  class Order < Dry::Struct\n{body}  end\nend\n"))
}

// A shared default is a constant of its own, and reads the class's above it.
#[test]
fn a_struct_default_reads_the_constants_above_it() {
    order("    CURRENCY = \"eur\"\n    TAGS = [CURRENCY, \"x\"].freeze\n    attribute? :currency, ::Shop::Types::Any.default([CURRENCY].freeze)\n    attribute? :tags, ::Shop::Types::Any.default({ all: TAGS }.freeze)\n")
        .run_ruby("o = Shop::Order.new({})\nraise [o.currency, o.tags].inspect unless [o.currency, o.tags] == [[\"eur\"], { all: [\"eur\", \"x\"] }]\n")
        .assert_passes();
}

// The class builds itself below its attributes, so the default is not last either.
#[test]
fn a_struct_default_is_there_for_the_statements_below_it() {
    order("    CURRENCY = \"eur\"\n    attribute? :currency, ::Shop::Types::Any.default([CURRENCY].freeze)\n    EMPTY = new({})\n")
        .run_ruby("raise Shop::Order::EMPTY.currency.inspect unless Shop::Order::EMPTY.currency == [\"eur\"]\n")
        .assert_passes();
}
