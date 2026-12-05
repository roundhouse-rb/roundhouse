//! A `json.<key> do … end` whose `json.array!` sits under nested `if`s,
//! beside a statement that does not touch the builder (#2185). The array
//! is the key's value on the path where it runs, the key is left out on
//! a path that writes nothing (`_merge_block` answers BLANK, `_set_value`
//! skips the key), and the other statement runs as written.
//!
//! Rails 8.1.4 + jbuilder 2.15.1 answers the rows below.

#[path = "support/emit_and_run.rs"]
#[allow(dead_code)]
mod emit_and_run;

const APPLICATION_RECORD: &str = "class ApplicationRecord < ActiveRecord::Base\n  primary_abstract_class\nend\n";

fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n    t.string \"kind\"\n    t.integer \"issued\", default: 0, null: false\n  end\nend\n",
        )
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: :show\nend\n")
        .write("app/models/application_record.rb", APPLICATION_RECORD)
        .write(
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  def codes\n    name.to_s.split(\",\")\n  end\nend\n",
        )
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::API\nend\n")
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def show\n    @widget = Widget.find(params[:id])\n  end\nend\n",
        )
        .write(
            "app/views/widgets/show.json.jbuilder",
            r#"json.name @widget.name
json.codes do
  if @widget.kind
    if @widget.kind == "special"
      json.array!(@widget.codes)
      @widget.update!(issued: @widget.issued + 1)
    end
  end
end
json.tail 1
"#,
        )
}

const SCRIPT: &str = r##"
require_relative "app/controllers/widgets_controller"
def render_for(widget)
  controller = WidgetsController.new
  controller.params = { "id" => widget.id.to_s, "format" => "json" }
  # A direct call skips the dispatcher, which is what reads `params[:format]` as the pinned format.
  controller.request_format = :json
  controller.process_action(:show)
  controller.body
end
none = Widget.create!(name: "x,y")
got = render_for(none)
raise "no kind: #{got}" unless got == %q({"name":"x,y","tail":1})
plain = Widget.create!(name: "x,y", kind: "plain")
got = render_for(plain)
raise "plain: #{got}" unless got == %q({"name":"x,y","tail":1})
raise "plain issued: #{Widget.find(plain.id).issued}" unless Widget.find(plain.id).issued == 0
special = Widget.create!(name: "x,y", kind: "special")
got = render_for(special)
raise "special: #{got}" unless got == %q({"name":"x,y","codes":["x","y"],"tail":1})
raise "special issued: #{Widget.find(special.id).issued}" unless Widget.find(special.id).issued == 1
puts "nested conditional array passed"
"##;

#[test]
fn an_array_under_nested_ifs_is_the_keys_value_and_other_statements_run() {
    app().run_ruby(SCRIPT).assert_passes();
}

/// A `next` in the key block ends that block under Jbuilder (the key is
/// skipped, the rest of the element is written). Written into the lowered
/// element's `map` block it would end the whole element (a nil element, so
/// `[,{...}]`), and in a top-level template it is a SyntaxError, so this
/// shape is not lowered as a value: no `next` reaches the emitted view.
#[test]
fn a_next_in_the_key_block_is_not_lowered_as_a_value() {
    let index = "json.array!(@widgets) do |widget|\n  json.codes do\n    next unless widget.kind\n    if widget.name\n      json.array!(widget.codes)\n    end\n  end\n  json.tail 1\nend\n";
    let show = "json.codes do\n  next unless @widget.kind\n  if @widget.name\n    json.array!(@widget.codes)\n  end\nend\njson.tail 1\n";
    let (dir, _) = app()
        .write("config/routes.rb", "Rails.application.routes.draw do\n  resources :widgets, only: [:index, :show]\nend\n")
        .write("app/views/widgets/index.json.jbuilder", index)
        .write("app/views/widgets/show.json.jbuilder", show)
        .emit(roundhouse::project::BuildTarget::Ruby);
    for view in ["index_json.rb", "show_json.rb"] {
        let src = std::fs::read_to_string(dir.join("app/views/widgets").join(view)).expect(view);
        assert!(!src.lines().any(|l| l.trim() == "next"), "{view}:\n{src}");
    }
}
