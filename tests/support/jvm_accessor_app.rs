use super::emit_and_run;

const WIDGET: &str = r##"class Widget < ApplicationRecord
  attr_reader :shade

  def paint
    @label = "l"
    @shade = "red"
    @is_open = true
    @note = "kept"
    "#{get_label}#{get_shade}#{@label}#{@shade}#{is_open}#{@note}"
  end

  def get_label
    "g"
  end

  def get_shade
    "s"
  end

  def get_name
    "n:#{name}"
  end

  def is_open
    name.nil? ? false : true
  end

  def set_count(value)
    @count = 1
    @count = value.to_i + 1
    nil
  end

  def tally
    set_count(4)
    "#{@count}"
  end

  def set_note
    "no argument"
  end

  def self.accessor_answers
    w = Widget.new(name: "w")
    [w.paint, w.shade, w.get_shade, w.get_name, w.name, w.tally, w.set_note]
  end
end
"##;

const CONTROLLER: &str = "class ProbesController < ApplicationController\n  def show\n    @label = \"l\"\n    @from = \"#{get_pal}\"\n  end\n\n  private\n\n  def get_label\n    \"g\"\n  end\n\n  def get_pal\n    \"p\"\n  end\nend\n";

#[allow(dead_code)]
pub const ANSWERS: &str = r#"["gslredtruekept", "red", "s", "n:w", "w", "5", "no argument"]"#;

pub fn probe_app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit(
            "db/schema.rb",
            "  add_foreign_key",
            "  create_table \"widgets\", force: :cascade do |t|\n    t.string \"name\"\n  end\n\n  add_foreign_key",
        )
        .write("app/models/widget.rb", WIDGET)
        .edit("app/controllers/application_controller.rb", "ActionController::Base\n", "ActionController::Base\n  def own\n    @pal = \"me\"\n  end\n\n")
        .write("app/controllers/probes_controller.rb", CONTROLLER)
        .write("app/views/probes/show.html.erb", "<p><%= @label %><%= @from %></p>\n")
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"show\", to: \"probes#show\"\n")
}
