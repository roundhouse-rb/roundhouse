//! `where` with a Range whose end is nil as it runs, against what Rails 8.1.4 answers (`nil_range/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub fn app() -> Overlay {
    empty_app()
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("nil_range/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/item.rb", include_str!("nil_range/item.rb"))
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "nil ranges passed"
"##,
        include_str!("nil_range/probe.rb"),
        include_str!("nil_range/rails.txt")
    )
}
