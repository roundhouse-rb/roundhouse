//! `|id, *|` and `|id,|` take the first of the Array a block is given: the
//! unnamed rest was dropped, so the block took the Array itself. What is no
//! Array is the parameter's as it is. Only where an element of a list is
//! yielded: a callback, a method and a lambda are what they were. The
//! script runs unchanged on Ruby 3.4, the page's test on Rails 8.1. The
//! targets that write no Ruby take the row whole, as they did.

use super::emit_and_run;

const PAGE: &str = r##"class Page
  def self.firsts(rows) = rows.map { |id, *| id }
  def self.heads(rows) = rows.map { |id,| id }
  def self.wholes(rows) = rows.map { |row| row }
  def self.named(rows) = rows.to_h { |id, *names| [ id, names ] }
  def self.each_first(rows)
    firsts = []
    rows.each { |id, *| firsts << id }
    firsts
  end

  def self.by_lambda(rows) = rows.map(&lambda { |row, *| row })
  def self.by_proc(rows) = rows.map(&proc { |id, *| id })

  def self.nested(rows) = rows.map { |id, *| rows.sum { |other,| other * id } }
  def self.read(rows) = rows.select { |id, *| id.present? && id.to_s > "1" }.map { |id, *| id.to_s }

  def self.beside_an_index
    rows = [ [ "a", "b" ], [ "c", "d" ] ]
    [ rows.each_with_index.map { |row, *| row.first }, rows.each.with_index(1).select { |row, *| row.join == "cd" } ]
  end

  def self.counted
    counts = { "a" => 1, "b" => 2 }
    [ counts.each_with_index.map { |(name, count), *| count + 1 }, counts.each_value.map { |count,| count } ]
  end

  define_method(:line) { |row,| row }
  COUNTED = lambda { |row,| row }

  class Counter
    def each(&block) = block.arity == 1 ? [ [ 5, 6 ] ].each { |row| block.call(row) } : []
    def firsts
      all = []
      each { |id,| all << id }
      all
    end
  end
end
"##;

const SCRIPT: &str = r##"def check(label, ok)
  raise "#{label} differs from Ruby" unless ok
end
rows = [ [ 1, "a", "b" ], [ 2, "c", "d" ] ]
check("|id, *|", Page.firsts(rows) == [ 1, 2 ])
check("|id, *| of a Hash", Page.firsts({ k: 1 }) == [ :k ])
check("|id, *| of no Array", Page.firsts([ 3, 4 ]) == [ 3, 4 ])
check("|id, *| in each", Page.each_first(rows) == [ 1, 2 ])
check("|id,|", Page.heads(rows) == [ 1, 2 ])
check("|row|", Page.wholes(rows) == rows)
check("|id, *names|", Page.named(rows) == { 1 => [ "a", "b" ], 2 => [ "c", "d" ] })
check("&lambda { |row, *| }", Page.by_lambda(rows) == rows)
check("&proc { |id, *| }", Page.by_proc(rows) == [ 1, 2 ])
check("one in another", Page.nested(rows) == [ 3, 6 ])
check("the row of an enumerator", Page.beside_an_index == [ [ "a", "c" ], [ [ [ "c", "d" ], 2 ] ] ])
check("the pair of an enumerator", Page.counted == [ [ 2, 3 ], [ 1, 2 ] ])
check("what its first element is", Page.read(rows) == [ "2" ])
check("a block's arity", Page::Counter.new.firsts == [ 5 ])
def one_argument?
  yield
  false
rescue ArgumentError
  true
end
check("define_method { |row,| }", Page.new.line([ 3, 4 ]) == [ 3, 4 ] && one_argument? { Page.new.line(1, 2) })
check("lambda { |row,| }", Page::COUNTED.call([ 3, 4 ]) == [ 3, 4 ] && one_argument? { Page::COUNTED.call(1, 2) })
puts "unnamed rest passed"
"##;

#[test]
fn an_unnamed_rest_takes_the_first_of_the_array() {
    let run = emit_and_run::empty_app().write("app/models/page.rb", PAGE).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("unnamed rest passed"), "{}", run.stdout);
}

/// In a page, in a Jbuilder template around its keys, and in a callback,
/// which is handed the record and no list's element.
#[test]
fn a_page_takes_the_first_of_each_row_and_a_callback_its_record() {
    const FILE: &str = "test/controllers/trips_controller_test.rb";
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/trips\", to: \"trips#index\"\n")
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  before_save { |article, *| article.title = article.title.strip }\n  def self.lengths(names) = names.index_with { |name, *| name.length }\n",
        )
        .write(
            "app/controllers/trips_controller.rb",
            r##"class TripsController < ApplicationController
  def index
    @stops = [ [ "Ghent", 4 ], [ "Lille", 9 ] ]
  end
end
"##,
        )
        .write("app/views/trips/index.html.erb", "<ul><% @stops.each do |town, *| %><li><%= town %></li><% end %></ul>\n")
        .write("app/views/trips/index.json.jbuilder", "@stops.each do |town,|\n  json.far town if town == \"Lille\"\nend\n")
        .write(
            FILE,
            r##"require "test_helper"

class TripsControllerTest < ActionDispatch::IntegrationTest
  test "a page lists the first of each row" do
    get "/trips"
    assert_response :success
    assert_includes response.body, "<ul><li>Ghent</li><li>Lille</li></ul>"
  end

  test "and so does a template that answers JSON" do
    get "/trips", as: :json
    assert_equal({ "far" => "Lille" }, JSON.parse(response.body))
  end

  test "a callback has its record, and a list of names its lengths" do
    assert_equal "Lille", Article.create!(title: " Lille ", body: "A body long enough.").title
    assert_equal({ "Ghent" => 5 }, Article.lengths([ "Ghent" ]))
  end
end
"##,
        )
        .run_test(FILE)
        .assert_passes();
}

/// A target that writes no Ruby is handed what it was handed before.
#[test]
fn a_typed_target_takes_the_element_as_it_did() {
    let (emitted, errors) = emit_and_run::real_blog()
        .edit(
            "app/models/article.rb",
            "class Article < ApplicationRecord\n",
            "class Article < ApplicationRecord\n  def self.keys = [[\"a\", \"b\"]].map { |key, *| key }\n  def self.words = [ \"a\", \"b\" ].map { |word,| word.upcase }\n",
        )
        .emit(roundhouse::project::BuildTarget::Python);
    assert!(errors.is_empty(), "{errors:?}");
    let model = std::fs::read_to_string(emitted.join("app/v2/models.py")).unwrap();
    for expected in ["[key for key in [[", "[word.upper() for word in ["] {
        assert!(model.contains(expected), "no {expected} in {model}");
    }
}
