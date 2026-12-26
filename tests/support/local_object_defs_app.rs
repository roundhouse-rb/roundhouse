//! Methods defined on one object held in a local, against what Ruby answers under Rails 8.1.4
//! (`local_object_defs/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", "ActiveRecord::Schema.define do\nend\n")
        .write("app/models/form/history.rb", include_str!("local_object_defs/forms.rb"))
        .write("app/models/parts.rb", include_str!("local_object_defs/parts.rb"))
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "object methods passed"
"##,
        include_str!("local_object_defs/probe.rb"),
        include_str!("local_object_defs/rails.txt")
    )
}
