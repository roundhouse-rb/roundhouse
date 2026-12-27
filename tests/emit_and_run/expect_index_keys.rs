//! `params.expect(items: [[:name]])` takes the rows of a Hash that stand under a number, as Rails 8.1.4.1 does.

use super::emit_and_run::real_blog;

const CONTROLLER: &str = r####"class BinsController < ApplicationController
  def index
    params.expect(items: [[:name]])
    render plain: "taken"
  end
end
"####;

const SCRIPT: &str = r####"require "stringio"
[
  ["items[0][name]=a&items[1][name]=b", 200],
  ["items[-1][name]=a", 200],
  ["items[foo][name]=a", 400],
  ["items[0][name]=a&items[foo][name]=b", 200],
  ["items[][name]=a&items[][name]=b", 200],
].each do |query, want|
  status, _headers, _body = Main.run_rack(
    "REQUEST_METHOD" => "GET",
    "PATH_INFO" => "/bins",
    "QUERY_STRING" => query,
    "HTTP_HOST" => "localhost",
    "rack.input" => StringIO.new("")
  )
  raise "#{query}: #{status}" unless status == want
end
mixed = { "items" => { "0" => { "name" => "a", "x" => "1" }, "foo" => { "name" => "b" } } }
rows = Params.expect_array(mixed, "items", ["name"], [])
raise rows.inspect unless rows == [{ "name" => "a" }]
puts "INDEX_KEYS_OK"
"####;

#[test]
fn rows_under_names_are_no_list_of_rows() {
    let run = real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/bins\", to: \"bins#index\"\n")
        .write("app/controllers/bins_controller.rb", CONTROLLER)
        .run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("INDEX_KEYS_OK"), "{}", run.stdout);
}
