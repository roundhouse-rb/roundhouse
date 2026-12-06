//! `json.merge!(value)` of a value known only at run time, compiled by
//! Spinel. The CRuby side, with Rails 8.1.4 + jbuilder 2.15.1's answer
//! for each case, is `jbuilder_merge_bang_of_an_untyped_value_is_checked_at_run_time`
//! in `jbuilder_merge.rs`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_untyped_merge_is_checked_at_run_time_under_spinel() {
    let overlay = emit_and_run::empty_app()
        .write(
            "app/controllers/application_controller.rb",
            "class ApplicationController < ActionController::API\nend\n",
        )
        .write(
            "app/models/application_record.rb",
            "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n",
        )
        .write(
            "db/schema.rb",
            "ActiveRecord::Schema[8.1].define(version: 1) do\n  create_table :widgets do |t|\n    t.string :name\n  end\nend\n",
        )
        .write(
            "app/models/widget.rb",
            "class Widget < ApplicationRecord\n  def peers\n    name == \"paired\" ? { \"left\" => \"a\", \"right\" => \"b\" } : nil\n  end\nend\n",
        )
        .write(
            "app/controllers/gizmos_controller.rb",
            "class GizmosController < ApplicationController\n  def index\n    @connection = params[:case] == \"empty\" ? {} : { \"region\" => \"north\", \"enabled\" => \"no\" }\n  end\nend\n",
        )
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def show\n    @widget = Widget.find(params[:id])\n  end\nend\n",
        )
        .write("app/views/gizmos/index.json.jbuilder", "json.enabled(true)\njson.merge!(@connection)\njson.tail 9\n")
        .write("app/views/widgets/show.json.jbuilder", "json.merge!(@widget.peers || {})\njson.name @widget.name\n")
        .write(
            "config/routes.rb",
            "Rails.application.routes.draw do\n  resources :gizmos, only: [:index]\n  resources :widgets, only: [:show]\nend\n",
        );
    let run = overlay.run_spinel(
        r#"
got = Views::Gizmos.index_json({ "region" => "north", "count" => "2" })
raise "hash: #{got}" unless got == "{\"enabled\":true,\"region\":\"north\",\"count\":\"2\",\"tail\":9}"
empty = {}
empty["unused"] = "x"
empty.delete("unused")
got = Views::Gizmos.index_json(empty)
raise "empty: #{got}" unless got == "{\"enabled\":true,\"tail\":9}"
msg = ""
begin
  Views::Gizmos.index_json({ "enabled" => "no" })
rescue => e
  msg = e.message
end
raise "earlier: #{msg}" unless msg.include?("merge! not supported") && msg.include?("\"enabled\"")
got = Views::Widgets.show_json(Widget.new(name: "paired"))
raise "paired: #{got}" unless got == "{\"left\":\"a\",\"right\":\"b\",\"name\":\"paired\"}"
got = Views::Widgets.show_json(Widget.new(name: "alone"))
raise "alone: #{got}" unless got == "{\"name\":\"alone\"}"
puts "ok"
"#,
    );
    run.assert_passes();
}
