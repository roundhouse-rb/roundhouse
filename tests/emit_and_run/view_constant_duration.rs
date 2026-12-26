//! `Article::OPEN_DAYS.days` in a template is the constant's Integer in
//! days, as it is in a model. A view is typed again once it is lowered,
//! without the app's constants, and that pass read a qualified constant as
//! a class of its own name: the duration pass left `.days` on it and the
//! page raised NoMethodError (lobsters' story pages ask
//! `Story::COMMENTABLE_DAYS.days.ago`). A class that answers a unit itself
//! still answers it.

#[path = "../support/prerequisite.rs"]
mod prerequisite;

use super::emit_and_run;

const VIEW: &str = r#"<%= Article::OPEN_DAYS.days.to_i %> <%= @written < Article::OPEN_DAYS.days.ago ? "closed" : "open" %> <% held = Article::OPEN_DAYS %><%= held.hours.to_i %> <%= Timetable::Slot.minutes %>"#;

const TIMETABLE: &str = "module Timetable\n  class Slot\n    def self.minutes\n      \"a quarter\"\n    end\n  end\nend\n";

const EXPECTED: &str = "7776000 open 324000 a quarter";

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("config/routes.rb", "  root \"articles#index\"\n", "  root \"articles#index\"\n  get \"/window\", to: \"windows#show\"\n")
        .edit("app/models/article.rb", "  validates :title, presence: true\n", "  OPEN_DAYS = 90\n\n  validates :title, presence: true\n")
        .write("app/models/timetable/slot.rb", TIMETABLE)
        .write(
            "app/controllers/windows_controller.rb",
            "class WindowsController < ApplicationController\n  layout false\n\n  def show\n    @written = 1.day.ago\n  end\nend\n",
        )
        .write("app/views/windows/show.html.erb", VIEW)
}

#[test]
fn a_constant_s_duration_in_a_template_is_its_integer_s() {
    app()
        .run_ruby(&format!(
            r##"status, _headers, body = Main.run_rack("REQUEST_METHOD" => "GET", "PATH_INFO" => "/window", "QUERY_STRING" => "", "rack.input" => StringIO.new(""))
text = +""
body.each {{ |part| text << part }}
raise "GET /window answered #{{status}}: #{{text[0, 300]}}" unless status == 200 && text.strip == {EXPECTED:?}
"##
        ))
        .assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn a_constant_s_duration_in_a_template_is_its_integer_s_on_spinel() {
    app()
        .run_spinel(&format!(
            r##"controller = WindowsController.new
controller.request_method = "GET"
controller.params = {{}}
controller.process_action(:show)
raise "window: #{{controller.body}}" unless controller.body.strip == {EXPECTED:?}
"##
        ))
        .assert_passes();
}

#[test]
fn active_support_answers_the_template_so() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/rails_oracle.rb");
    let script = format!(
        r##"require {helper:?}
unless RailsOracle.available?("activesupport")
  warn "skipping the template's oracle: #{{RailsOracle.label}} needs activesupport"
  exit 77
end
RailsOracle.activate("activesupport")
require "active_support/all"
require "erb"
module Article
  OPEN_DAYS = 90
end
{TIMETABLE}
@written = 1.day.ago
print ERB.new(ENV.fetch("RH_VIEW")).result(binding)
"##
    );
    let Some(output) = prerequisite::output_of(std::process::Command::new("ruby").args(["-e", &script]).env("RH_VIEW", VIEW)) else {
        return;
    };
    if output.status.code() == Some(77) {
        prerequisite::missing(String::from_utf8_lossy(&output.stderr).trim());
        return;
    }
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), EXPECTED);
}
