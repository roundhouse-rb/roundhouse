//! `json.merge!(hash)` merges the hash's pairs into the object.
//!
//! Jbuilder's `merge!` adds each pair of its argument to the object
//! being built. The lowering took `merge!` for a key, so the template
//! wrote `"merge!":"{kind: \"widget\", version: 2}"`. A literal Hash
//! whose keys the object sets nowhere else now writes its pairs. Any
//! other value (an ivar, a method's answer, typed or not) is checked
//! when the template runs: a Hash writes its pairs, and nil, a non-Hash
//! or a key the object also sets raises, as Jbuilder's answer there is
//! not one pair per entry. An Array literal, or a literal over a key the
//! object may already set, is refused where it stands.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn jbuilder_merge_bang_merges_pairs() {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/gizmos_controller.rb",
            r#"class GizmosController < ApplicationController
  def index; end

  def show; end

  def create
    @extra = { "region" => "north" }
  end
end
"#,
        )
        .write(
            "app/views/gizmos/index.json.jbuilder",
            "json.merge!({ kind: \"widget\", \"version\" => 2 })\njson.done true\n",
        )
        .write("app/views/gizmos/show.json.jbuilder", "json.merge!({})\njson.id 1\n")
        .write("app/views/gizmos/create.json.jbuilder", "json.merge!(@extra)\njson.id 1\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index show create]\nend\n")
        .run_ruby(
            r##"
def probe(path, query = "", verb = "GET")
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => verb, "PATH_INFO" => path, "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  [status, text]
end
got = probe("/gizmos.json")
raise "index #{got.inspect}" unless got == [200, %({"kind":"widget","version":2,"done":true})]
got = probe("/gizmos/1.json")
raise "show #{got.inspect}" unless got == [200, %({"id":1})]
# An ivar's type is not known to the template: its pairs are written
# when the template runs.
got = probe("/gizmos.json", "", "POST")
raise "create #{got.inspect}" unless got == [200, %({"region":"north","id":1})]
puts "ALL OK"
"##,
        )
        .assert_passes();
}

/// A literal `merge!` repeating a key the object already set adds to what
/// it holds, as Rails 8.1.4 + jbuilder 2.15.1 deep-merges a String key.
#[test]
fn jbuilder_merge_bang_over_a_set_key_adds_to_it() {
    let run = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/gizmos_controller.rb", "class GizmosController < ApplicationController\n  def index; end\nend\n")
        .write(
            "app/views/gizmos/index.json.jbuilder",
            "json.profile do\n  json.name \"a\"\nend\njson.merge!(\"profile\" => { \"age\" => 2 })\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index]\nend\n")
        .run_ruby(
            r##"
require "stringio"
_status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gizmos.json", "QUERY_STRING" => "", "HTTP_ACCEPT" => "application/json", "rack.input" => StringIO.new(""))
text = +""
body.each { |part| text << part }
puts text
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("{\"profile\":{\"name\":\"a\",\"age\":2}}\n"), "{}", run.stdout);
}

/// `json.merge!([1, 2])` is an Array merge (jbuilder 2.15.1: `[1,2]`
/// alone, `Jbuilder::MergeError` after a pair), not a Hash to iterate.
#[test]
fn jbuilder_merge_bang_of_an_array_is_the_array() {
    let run = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write("app/controllers/gizmos_controller.rb", "class GizmosController < ApplicationController\n  def index; end\nend\n")
        .write("app/views/gizmos/index.json.jbuilder", "json.merge!([1, 2])\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index]\nend\n")
        .run_ruby(
            r##"
require "stringio"
_status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gizmos.json", "QUERY_STRING" => "", "HTTP_ACCEPT" => "application/json", "rack.input" => StringIO.new(""))
text = +""
body.each { |part| text << part }
puts text
"##,
        );
    run.assert_passes();
    assert!(run.stdout.contains("[1,2]\n"), "{}", run.stdout);
}

/// A literal `merge!` stays sound beside an extract whose attribute list
/// is dynamic (`json.call(obj, params[:extra])`): the run-time name is
/// one of the record's columns or raises, so it sets no key the merge
/// could collide with. Rails 8.1 + jbuilder 2.15 answers
/// `{"label":"WIDGET","id":1,"price":5,"short":"WI"}` without `extra`,
/// `{"label":"WIDGET","id":1,"price":5,"name":"widget","short":"WI"}`
/// with `extra=name`, and `NoMethodError` with `extra=label`.
#[test]
fn jbuilder_literal_merge_beside_a_dynamic_extract_lowers() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n    t.integer \"price\"\n  end\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def show\n    @widget = Widget.find(params[:id])\n  end\nend\n",
        )
        .write(
            "app/views/widgets/show.json.jbuilder",
            r#"json.merge!({ label: label = @widget.name.upcase })
json.call(@widget, :id, :price)
json.call(@widget, params[:extra]) if params[:extra].present?
json.short(label[0, 2])
"#,
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: %i[show]\nend\n")
        .run_ruby(
            r##"
def probe(path, query = "")
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  [status, text]
end
w = Widget.create!(name: "widget", price: 5)
got = probe("/widgets/#{w.id}.json")
raise "show #{got.inspect}" unless got == [200, %({"label":"WIDGET","id":#{w.id},"price":5,"short":"WI"})]
got = probe("/widgets/#{w.id}.json", "extra=name")
raise "extra #{got.inspect}" unless got == [200, %({"label":"WIDGET","id":#{w.id},"price":5,"name":"widget","short":"WI"})]
missing = begin
  probe("/widgets/#{w.id}.json", "extra=label")
  nil
rescue NoMethodError => e
  e.message
end
raise "extra=label #{missing.inspect}" unless missing == "undefined method 'label' for an instance of Widget"
puts "ALL OK"
"##,
        )
        .assert_passes();
}

/// `json.merge!(value)` of a value whose type the template does not know
/// (an ivar the controller builds, a method that answers a Hash or nil):
/// checked when the template runs. Rails 8.1.4 + jbuilder 2.15.1 answer,
/// for `json.enabled(true); json.merge!(@connection); json.tail 9`:
///
/// - `{"region" => "north", count: 2}`: `{"enabled":true,"region":"north","count":2,"tail":9}`
/// - `{}`: `{"enabled":true,"tail":9}`
/// - `{"enabled" => false}`: deep-merged into the earlier pair, `{"enabled":false,"tail":9}`
/// - `{enabled: false}`: 500, `detected duplicate key "enabled"`
/// - `{"tail" => 1}`: replaced by the later pair in place, `{"enabled":true,"tail":9}`
/// - `{tail: 1}`: 500, `detected duplicate key "tail"`
/// - `{a: 1, "a" => 2}`: 500, `detected duplicate key "a"`
/// - `nil`: the whole object becomes `null`, and a later pair raises `Jbuilder::NullError`
/// - `[1, 2]`, `3`: 500, `Jbuilder::MergeError` (`Can't merge [1, 2] into {"enabled" => true}`)
///
/// Pairs written as a stream cannot be taken back, merged into or
/// replaced by `null`, so every case but the first two raises a
/// `merge! not supported` error naming why, before the merge writes any
/// pair, rather than write a second `"enabled"` or a wrong object.
#[test]
fn jbuilder_merge_bang_of_an_untyped_value_is_checked_at_run_time() {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\" do |t|\n    t.string \"name\"\n  end\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n",
        )
        .write(
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  def peers\n    name == \"paired\" ? { \"left\" => 1, right: \"b\" } : nil\n  end\nend\n",
        )
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/gizmos_controller.rb",
            r#"class GizmosController < ApplicationController
  def index
    @connection =
      case params[:case]
      when "hash" then { "region" => "north", count: 2 }
      when "empty" then {}
      when "earlier" then { "enabled" => false }
      when "earlier_sym" then { enabled: false }
      when "later" then { "tail" => 1 }
      when "twice" then { a: 1, "a" => 2 }
      when "array" then [1, 2]
      when "int" then 3
      end
  end
end
"#,
        )
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def show\n    @widget = Widget.find(params[:id])\n  end\nend\n",
        )
        .write("app/views/gizmos/index.json.jbuilder", "json.enabled(true)\njson.merge!(@connection)\njson.tail 9\n")
        .write("app/views/widgets/show.json.jbuilder", "json.merge!(@widget.peers || {})\njson.id @widget.id\n")
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index]\n  resources :widgets, only: %i[show]\nend\n",
        )
        .run_ruby(
            r##"
def probe(path, query = "")
  status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => path, "QUERY_STRING" => query, "rack.input" => StringIO.new(""))
  text = +""
  body.each { |part| text << part }
  [status, text]
end
def refusal(path, query)
  got = probe(path, query)
  "rendered #{got.inspect}"
rescue RuntimeError => e
  e.message
end
got = probe("/gizmos.json", "case=hash")
raise "hash #{got.inspect}" unless got == [200, %({"enabled":true,"region":"north","count":2,"tail":9})]
got = probe("/gizmos.json", "case=empty")
raise "empty #{got.inspect}" unless got == [200, %({"enabled":true,"tail":9})]
{
  "earlier" => "\"enabled\"", "earlier_sym" => "\"enabled\"", "later" => "\"tail\"", "twice" => "\"a\"",
  "nil" => "nil", "array" => "not a Hash", "int" => "not a Hash"
}.each do |c, why|
  msg = refusal("/gizmos.json", "case=#{c}").to_s
  raise "#{c} #{msg.inspect}" unless msg.include?("merge! not supported") && msg.include?(why)
end
paired = Widget.create!(name: "paired")
got = probe("/widgets/#{paired.id}.json")
raise "paired #{got.inspect}" unless got == [200, %({"left":1,"right":"b","id":#{paired.id}})]
alone = Widget.create!(name: "alone")
got = probe("/widgets/#{alone.id}.json")
raise "alone #{got.inspect}" unless got == [200, %({"id":#{alone.id}})]
puts "ALL OK"
"##,
        )
        .assert_passes();
}

/// The locals a checked `merge!` binds are named apart from the
/// template's own: a view reading `@merge_hash0` takes a parameter
/// named `merge_hash0`, which the merge's first temporary used to
/// overwrite with the merged Hash. A local the template writes only
/// through `||=` is its own too. Rails 8.1.4 + jbuilder 2.15.1:
/// `{"region":"north","label":"tag","note":"op"}`.
#[test]
fn jbuilder_checked_merge_temporaries_keep_the_templates_names() {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/gizmos_controller.rb",
            "class GizmosController < ApplicationController\n  def index\n    @extra = { \"region\" => \"north\" }\n    @merge_hash0 = \"tag\"\n  end\nend\n",
        )
        .write(
            "app/views/gizmos/index.json.jbuilder",
            "json.merge!(@extra)\njson.label @merge_hash0\njson.note(merge_keys0 ||= \"op\")\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index]\nend\n")
        .run_ruby(
            r##"
status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/gizmos.json", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
body.each { |part| text << part }
raise "index #{[status, text].inspect}" unless [status, text] == [200, %({"region":"north","label":"tag","note":"op"})]
puts "ALL OK"
"##,
        )
        .assert_passes();
}

/// `json.merge!(*args)` passes the splatted elements as its arguments,
/// which the checked path, binding its one argument as written, would
/// turn into an Array. The statement stays refused.
#[test]
fn jbuilder_merge_bang_of_a_splat_is_refused() {
    let (tree, errors) = emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/gizmos_controller.rb",
            "class GizmosController < ApplicationController\n  def index\n    @args = [{ \"region\" => \"north\" }]\n  end\nend\n",
        )
        .write("app/views/gizmos/index.json.jbuilder", "json.merge!(*@args)\njson.id 1\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :gizmos, only: %i[index]\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:?}");
    let view = std::fs::read_to_string(tree.join("app/views/gizmos/index_json.rb")).expect("view emitted");
    assert!(
        view.contains("jbuilder merge! not supported") && !view.contains("merge_hash"),
        "a splatted merge! must be refused, not bound as one value:\n{view}"
    );
}
