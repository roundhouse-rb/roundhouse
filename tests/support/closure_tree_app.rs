//! Trees of `has_closure_tree`, against what the gem (9.8.0) answers under Rails 8.1.4 (`closure_tree/oracle.rb`).

use super::emit_and_run::{Overlay, empty_app};

pub const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    closure_tree (9.8.0)\n      activerecord (>= 7.2.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  closure_tree\n";

pub fn app() -> Overlay {
    empty_app()
        .write("Gemfile.lock", LOCK)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("db/schema.rb", include_str!("closure_tree/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/region.rb", include_str!("closure_tree/region.rb"))
        .write("app/models/book.rb", include_str!("closure_tree/book.rb"))
        .write("app/models/shelf.rb", include_str!("closure_tree/shelf.rb"))
}

pub fn script() -> String {
    format!(
        r##"{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "closure trees passed"
"##,
        include_str!("closure_tree/probe.rb"),
        include_str!("closure_tree/rails.txt")
    )
}
