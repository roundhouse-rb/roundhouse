//! HAML attributes in the order Haml writes them (#708), and the `#id` shortcut beside a hash `id:` (#707). The page is
//! what Haml 7.5.1's `AttributeBuilder` answers for the same attributes.

use super::emit_and_run;

const PAGE: &str = "%a{ title: 't', href: '/w', class: 'g', data: { x: 1 } }\n\
%a.k#i{ title: 't', :zeta => 1, 'data-b' => 2, data: { b_c: 1, a: 3 }, aria: { label: 'x' } }\n\
#gadget{ id: 'widget' }\n\
#a{ id: @none }\n\
#a{ id: false }\n\
#a{ id: '' }\n\
#a{ id: 'false' }\n\
- id = 'w'\n\
#a{ id: }\n\
#a{ class: (id = 'after'), id: }\n\
%p{ data: { b: (@nested << 1).size, a: 2 } }\n\
#a{ id: ['b', @none, 'c'] }\n\
#a{ data: { id: 'x' } }\n\
#a{ 'id' => @word, uuid: 'u' }\n\
%p{ b: (@ticks << 1).size, a: (@ticks << 2).size }\n\
%i= @ticks.join\n\
%p{ a: (@nested << 1).size, :'z' => (@nested << 2).size }\n";

pub const WANT: &str = "<a class=\"g\" data-x=\"1\" href=\"/w\" title=\"t\"></a>\
<a aria-label=\"x\" class=\"k\" data-a=\"3\" data-b-c=\"1\" data-b=\"2\" id=\"i\" title=\"t\" zeta=\"1\"></a>\
<div id=\"gadget_widget\"></div>\
<div id=\"a\"></div>\
<div id=\"a\"></div>\
<div id=\"a_\"></div>\
<div id=\"a_false\"></div>\
<div id=\"a_w\"></div>\
<div class=\"after\" id=\"a_after\"></div>\
<p data-a=\"2\" data-b=\"1\"></p>\
<div id=\"a_b_c\"></div>\
<div data-id=\"x\" id=\"a\"></div>\
<div id=\"a_w\" uuid=\"u\"></div>\
<p a=\"1\" b=\"2\"></p>\
<i>21</i>\
<p a=\"2\" z=\"3\"></p>";

pub const SCRIPT: &str = r#"
require_relative "app/controllers/widgets_controller"
controller = WidgetsController.new
controller.process_action(:index)
raise "status #{controller.status}" unless controller.status == 200
puts controller.body.delete("\n")
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::empty_app()
        .write("app/controllers/application_controller.rb", "class ApplicationController < ActionController::Base\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\n  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\nend\n")
        .write("config/routes.rb", "Rails.application.routes.draw do\n  get \"/widgets\", to: \"widgets#index\"\nend\n")
        .write(
            "app/controllers/widgets_controller.rb",
            "class WidgetsController < ApplicationController\n  def index\n    @word = \"w\"\n    @none = nil\n    @ticks = []\n    @nested = []\n  end\nend\n",
        )
        .write("app/views/widgets/index.html.haml", PAGE)
}
