//! `has_encrypted`, against what the lockbox gem (2.2.0) answers under Rails 8.1.4 (`lockbox/oracle.rb`), which also reads
//! what `runtime/gems/lockbox` encrypts there.

use super::emit_and_run::{Overlay, empty_app};

pub const LOCK: &str = "GEM\n  remote: https://rubygems.org/\n  specs:\n    lockbox (2.2.0)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  lockbox\n";

pub fn app() -> Overlay {
    empty_app()
        .write("Gemfile.lock", LOCK)
        .write("config/routes.rb", "Rails.application.routes.draw do\nend\n")
        .write("config/initializers/lockbox.rb", "Lockbox.master_key = \"0f\" * 32\n")
        .write("db/schema.rb", include_str!("lockbox/schema.rb"))
        .write("app/models/application_record.rb", "class ApplicationRecord < ActiveRecord::Base\n  self.abstract_class = true\nend\n")
        .write("app/models/account.rb", include_str!("lockbox/account.rb"))
        .write("app/models/keeper.rb", include_str!("lockbox/keeper.rb"))
}

pub fn script() -> String {
    format!(
        // A script does not run the app's initializers.
        r##"Lockbox.master_key = "0f" * 32
GEM_TEXTS = {:?}.split("\n")
{}
WANT = {:?}.split("\n")
raise "#{{LINES.size}} lines, want #{{WANT.size}}" unless LINES.size == WANT.size
apart = WANT.zip(LINES).reject {{ |want, got| want == got }}
raise apart.map {{ |want, got| "want #{{want}}\n got #{{got}}" }}.join("\n") unless apart.empty?
puts "lockbox passed"
"##,
        include_str!("lockbox/gem_texts.txt"),
        include_str!("lockbox/probe.rb"),
        include_str!("lockbox/rails.txt")
    )
}
