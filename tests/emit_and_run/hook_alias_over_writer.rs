//! An included hook's `alias_method` over a writer the controller aliased first (roundhouse#2666), as Rails 8.1.4.

use super::hook_alias_over_accessor_app::{app, script};

const CONCERN: &str = "module Hooked\n  extend ActiveSupport::Concern\n\n  def discard(value)\n    \"discarded\"\n  end\n\n  included do\n    alias_method :value=, :discard\n  end\nend\n";
const WRITES: &str = "\n  include Hooked\n\n  def discard(v)\n    @value = \"late\"\n  end\n\n  def written\n    @value = \"unset\"\n    self.value = \"set\"\n    @value\n  end\n\n  def saved_written\n    @value = \"unset\"\n    self.saved = \"set\"\n    @value\n  end\n";

#[test]
fn a_hooks_setter_alias_replaces_an_aliased_writer() {
    app(CONCERN, &format!("  attr_writer :value\n  alias saved= value=\n{WRITES}"), "[written, saved_written]").run_ruby(&script(r#"["unset","set"]"#)).assert_passes();
}

#[test]
fn a_hooks_setter_alias_leaves_the_reader_of_an_accessor() {
    app(CONCERN, &format!("  attr_accessor :value\n  alias saved= value=\n  alias got value\n{WRITES}"), "[written, saved_written, value, got]")
        .run_ruby(&script(r#"["unset","set","set","set"]"#))
        .assert_passes();
}
