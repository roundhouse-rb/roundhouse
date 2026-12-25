//! ActiveModel forms that write their includes from the root and prepend a module, against what Rails 8.1.4 answers
//! (`prepended_form/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write("app/models/form/scheme.rb", include_str!("prepended_form/forms.rb"))
        .write("app/models/form/bare.rb", include_str!("prepended_form/bare.rb"))
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "prepended forms passed"
"##,
        include_str!("prepended_form/probe.rb"),
        include_str!("prepended_form/rails.txt")
    )
}
