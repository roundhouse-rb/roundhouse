//! An included hook's `alias_method` over a reader the controller aliased first (roundhouse#2659), as Rails 8.1.4.

use super::hook_alias_over_accessor_app::{app, script};

const CONCERN: &str = "module Hooked\n  extend ActiveSupport::Concern\n\n  def value\n    \"real\"\n  end\n\n  included do\n    alias_method :label, :value\n  end\nend\n";

fn case(body: &str, read: &str, want: &str) {
    app(CONCERN, &format!("{body}\n  def value\n    \"own\"\n  end\n"), read).run_ruby(&script(want)).assert_passes();
}

#[test]
fn a_hooks_alias_replaces_a_reader_defined_again_and_aliased() {
    case("  attr_reader :label\n\n  def label\n    \"old\"\n  end\n\n  alias saved label\n\n  include Hooked\n", "[label, saved]", r#"["real","old"]"#);
}

#[test]
fn a_hooks_alias_replaces_an_aliased_reader_and_the_alias_reads_on() {
    case("  attr_reader :label\n  alias_method \"saved\", \"label\"\n\n  include Hooked\n", "[@label = \"kept\", label, saved]", r#"["kept","real","kept"]"#);
}

#[test]
fn a_reader_over_the_def_is_what_its_alias_keeps() {
    case("  def label\n    \"old\"\n  end\n  attr_reader :label\n  alias first label\n  alias saved first\n\n  include Hooked\n", "[@label = \"kept\", label, saved]", r#"["kept","real","kept"]"#);
}

#[test]
fn a_hooks_def_replaces_an_aliased_reader() {
    let concern = "module Hooked\n  extend ActiveSupport::Concern\n\n  included do\n    def label\n      \"hook\"\n    end\n  end\nend\n";
    app(concern, "  attr_reader :label\n  alias saved label\n\n  include Hooked\n", "[@label = \"kept\", label, saved]")
        .run_ruby(&script(r#"["kept","hook","kept"]"#))
        .assert_passes();
}
