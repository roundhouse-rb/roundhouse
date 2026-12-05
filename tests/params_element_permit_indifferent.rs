//! A permitted element of `params.require(:list)` read by a Symbol key,
//! in the helper that builds the list and in a caller's block over it.
//!
//! Rails' element is an `ActionController::Parameters`, and so is what
//! its `permit` and `reverse_merge` answer: indifferent, so
//! `permit(...).reverse_merge(size: 1)` fills the `"size"` the request
//! left out, and a caller's `attrs[:kind]`, `attrs.except(:kind, :note)`
//! and `attrs.merge(kind: ...)` name the keys the request sent. The
//! lowered element is the request's String-keyed Hash (#2191), but only
//! calls on the element itself took String keys: the defaults kept their
//! Symbol keys beside the request's String ones, and the caller's block,
//! over a helper rather than `params.require(:list)`, kept every Symbol.
//!
//! Rails 8.1.4 (actionpack 8.1.4) answers the rows below.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"kind\"\n    t.integer \"size\"\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: :create\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write("app/models/widget.rb", "class Widget < ApplicationRecord\nend\n")
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/widgets_controller.rb",
            r#"class WidgetsController < ApplicationController
  def create
    widget_list_params.each do
      kind = it[:kind]
      Widget.create!(it.except(:kind, :note).merge(kind: kind.to_s.upcase))
    end
    head :created
  end

  private

  def widget_list_params
    params.require(:widgets).map do
      it.expect(:kind)
      it[:name] = it[:name].upcase if it[:name]
      it.permit(:name, :kind, :size, :note).reverse_merge(size: 1)
    end
  end
end
"#,
        )
}

const SCRIPT: &str = r##"
require_relative "app/controllers/widgets_controller"
controller = WidgetsController.new
controller.params = { "widgets" => [{ "name" => "a", "kind" => "x", "size" => 3, "note" => "n" }, { "name" => "b", "kind" => "y" }] }
controller.process_action(:create)
got = Widget.all.order(:name).map { |w| [w.name, w.kind, w.size] }
want = [["A", "X", 3], ["B", "Y", 1]]
raise "created: #{got.inspect}" unless got == want
puts "permitted element passed"
"##;

#[test]
fn a_permitted_element_reads_its_keys_by_symbol() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// The app above with `controller` as the widgets controller.
fn app_with(controller: &str) -> emit_and_run::Overlay {
    app().write("app/controllers/widgets_controller.rb", controller)
}

/// Create with `body`, the request's list being one `{ "name" => "a" }`, and `extra` beside it.
fn created(controller: &str, extra: &str) -> String {
    format!(
        r##"
require_relative "app/controllers/widgets_controller"
controller = WidgetsController.new
controller.params = {{ "widgets" => [{{ "name" => "a" }}]{extra} }}
controller.process_action(:create)
got = Widget.order(:id).map {{ |w| [w.name, w.kind] }}
{controller}
puts "derived keys passed"
"##
    )
}

/// A singleton method of the same name is the class's own: a bare call in another singleton method reads it, and
/// its Symbol-keyed Hashes keep their Symbol reads.
#[test]
fn a_singleton_method_named_like_a_list_helper_keeps_its_symbol_keys() {
    let ctl = r#"class WidgetsController < ApplicationController
  def self.widget_list_params
    [{ name: "class" }]
  end

  def self.names
    widget_list_params.map { |item| item[:name] }
  end

  def create
    widget_list_params.each { |item| Widget.create!(name: item[:name]) }
    head :created
  end

  private

  def widget_list_params
    params.require(:widgets).map { |item| item.permit(:name) }
  end
end
"#;
    let check = r#"raise "names: #{WidgetsController.names.inspect}" unless WidgetsController.names == ["class"]
raise "created: #{got.inspect}" unless got == [["a", nil]]"#;
    app_with(ctl).run_ruby(&created(check, "")).assert_passes();
}

/// A helper that can answer another list (`return [...] if …`) is not read as answering the elements: the other
/// list's Symbol keys stay what a caller names.
#[test]
fn a_helper_with_another_return_is_not_an_element_list() {
    let ctl = r#"class WidgetsController < ApplicationController
  def create
    widget_list_params.each { |row| Widget.create!(row.except(:kind)) }
    head :created
  end

  private

  def widget_list_params
    return [{ kind: "fallback", name: "f" }] if params[:preview]
    params.require(:widgets).map { |item| item.permit(:name, :kind) }
  end
end
"#;
    let check = r#"raise "created: #{got.inspect}" unless got == [["f", nil]]"#;
    app_with(ctl).run_ruby(&created(check, ", \"preview\" => \"1\"")).assert_passes();
}

fn derived(line: &str, want: &str) {
    let ctl = format!(
        "class WidgetsController < ApplicationController\n  def create\n    params.require(:widgets).each do |item|\n      {line}\n    end\n    head :created\n  end\nend\n"
    );
    let check = format!("raise \"created: #{{got.inspect}}\" unless got == {want}");
    app_with(&ctl).run_ruby(&created(&check, "")).assert_passes();
}

/// `fetch` with a default block on a Hash built from the element names the String key the merge wrote.
#[test]
fn a_derived_fetch_with_a_block_reads_the_string_key() {
    derived(r#"Widget.create!(name: "fetch=#{item.merge(kind: "x").fetch(:kind) { "fallback" }}")"#, r#"[["fetch=x", nil]]"#);
}

/// `member?` on a Hash built from the element names the String key the merge wrote.
#[test]
fn a_derived_member_reads_the_string_key() {
    derived(r#"Widget.create!(name: "member=#{item.merge(kind: "x").member?(:kind)}")"#, r#"[["member=true", nil]]"#);
}

/// A merged Hash that is not a literal keeps its own keys, so `except` after it names them as written.
#[test]
fn a_nonliteral_merge_keeps_symbol_keys_downstream() {
    derived("extra = { kind: \"x\" }\n      Widget.create!(item.permit(:name).merge(extra).except(:kind))", r#"[["a", nil]]"#);
}

/// `Parameters#merge` takes no block (actionpack 8.1.4: `def merge(other_hash)`), so Rails never runs one: the
/// argument's `kind` wins over the request's. Once the merged literal's keys are the element's String keys, the
/// emitted `Hash#merge` would see the conflict and call the block, so the block is dropped.
#[test]
fn a_derived_merge_ignores_its_block_as_rails_does() {
    let ctl = r##"class WidgetsController < ApplicationController
  def create
    params.require(:widgets).each do |item|
      Widget.create!(item.permit(:name, :kind).merge(kind: "x") { raise "unexpected" })
    end
    head :created
  end
end
"##;
    let script = created(r#"raise "created: #{got.inspect}" unless got == [["a", "x"]]"#, "")
        .replace(r#"[{ "name" => "a" }]"#, r#"[{ "name" => "a", "kind" => "k" }]"#);
    app_with(ctl).run_ruby(&script).assert_passes();
}

/// A parameter default runs in the instance like the body: a block there over the list helper reads the elements'
/// String keys too.
#[test]
fn a_parameter_default_over_a_list_helper_reads_string_keys() {
    let ctl = r#"class WidgetsController < ApplicationController
  def create(names = widget_list_params.map { |row| row[:name] })
    Widget.create!(name: names.inspect)
    head :created
  end

  private

  def widget_list_params
    params.require(:widgets).map { |item| item.permit(:name) }
  end
end
"#;
    let check = r#"raise "created: #{got.inspect}" unless got == [[%q(["a"]), nil]]"#;
    app_with(ctl).run_ruby(&created(check, "")).assert_passes();
}

/// `merge!`, `reverse_merge!` and `with_defaults!` answer the receiver, mutated (`Parameters#merge!` returns
/// `self`), so a call after one names the String keys the merge wrote: `except(:kind)` drops the merged kind.
#[test]
fn a_call_after_a_bang_merge_reads_the_string_keys() {
    derived(
        "Widget.create!(item.permit(:name).merge!(kind: \"x\").except(:kind))\n      \
         Widget.create!(item.permit(:name).reverse_merge!(kind: \"x\").except(:kind))\n      \
         Widget.create!(item.permit(:name).with_defaults!(kind: \"x\").except(:kind))",
        r#"[["a", nil], ["a", nil], ["a", nil]]"#,
    );
}
