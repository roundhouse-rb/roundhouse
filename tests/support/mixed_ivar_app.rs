use super::emit_and_run;

const WIDGET: &str = r#"class Widget < ApplicationRecord
  attr_reader :state

  def label
    @name_tag = "none"
  end

  def renumber
    @name_tag = 2
  end

  def shown
    "tag=#{@name_tag}"
  end

  def bump
    @name_tag = 4
    @name_tag + 1
  end

  def loud
    @name_tag = "abc"
    @name_tag.upcase
  end

  def unset?
    @name_tag.nil?
  end

  def start
    @state = "new"
  end

  def finish
    @state = 3
  end

  def ratio
    @rate = 1
    @rate = 1.5
  end

  def scale
    @factor = 1.5
    @factor = 0
  end

  def same
    @steady = "a"
    @steady = "b"
  end

  def self.tag_answers
    w = Widget.new
    before = w.unset?
    [before, w.label, w.shown, w.renumber, w.shown, w.unset?, w.bump, w.loud, w.start, w.state, w.finish, w.state, w.ratio, w.scale, w.same]
  end
end
"#;

const CONTROLLER: &str = "class ProbesController < ApplicationController\n  def show\n    @tag = \"s\"\n  end\n\n  def count\n    @tag = 5\n  end\n\n  def owner\n    @boss = 7\n  end\nend\n";

#[allow(dead_code)]
pub const ANSWERS: &str = r#"[true, "none", "tag=none", 2, "tag=2", false, 5, "ABC", "new", "new", 3, 3, 1.5, 0, "b"]"#;

pub fn probe_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key",
            "  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  add_foreign_key",
        )
        .write("app/models/widget.rb", WIDGET)
        .edit("app/controllers/application_controller.rb", "ActionController::Base\n", "ActionController::Base\n  def own\n    @boss = \"me\"\n  end\n\n")
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write("app/views/probes/show.html.erb", "<p><%= @tag %></p>\n")
        .write("app/views/probes/count.html.erb", "<p><%= @tag %></p>\n")
        .write("app/views/probes/owner.html.erb", "<p><%= @boss %></p>\n")
        .edit(
            "config/routes.rb",
            "  root \"articles#index\"\n",
            "  root \"articles#index\"\n  get \"show\", to: \"probes#show\"\n  get \"count\", to: \"probes#count\"\n  get \"owner\", to: \"probes#owner\"\n",
        )
}
