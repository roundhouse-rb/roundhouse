//! `EMPTY = "" unless defined?(EMPTY)` in a module body with no method of
//! its own (phony's `Phony`): the write, as Ruby runs it the first time,
//! so the module and its constant exist for the class nested in it and for
//! the app. Plain Ruby answers `""` for both reads.

use super::module_conditional_constant_app::{SCRIPT, app};

#[test]
fn a_conditional_constant_defines_its_module() {
    let run = app().run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("probe passed"), "{}", run.stdout);
}

/// Two conditional writes of one constant in reopenings: only the first loaded counts, an order the reopenings here do
/// not carry, so the constant stays reported rather than taking either value.
#[test]
fn two_conditional_writes_of_one_constant_stay_reported() {
    let (_, errors) = app()
        .write(
            "app/models/kit.rb",
            "module Kit\n  LIMIT = 3 unless defined?(LIMIT)\nend\n\nmodule Kit\n  LIMIT = 9 unless defined?(LIMIT)\nend\n",
        )
        .write("app/models/kit_user.rb", "class KitUser\n  def self.limit\n    Kit::LIMIT\n  end\nend\n")
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("Kit::LIMIT")), "{errors:?}");
}

/// An enclosing namespace already holding the name: `defined?(X)` finds `Outer::X` and Ruby skips the write, so
/// `Inner` has no `X` of its own. The write is not kept; the read qualified to `Outer::Inner::X` at ingest stays
/// reported rather than answering 1, until lexical lookup decides it.
#[test]
fn a_write_an_enclosing_constant_skips_is_not_kept() {
    let (_, errors) = app()
        .write(
            "app/models/outer.rb",
            "module Outer\n  X = 9\n\n  module Inner\n    X = 1 unless defined?(X)\n\n    def self.x\n      X\n    end\n  end\nend\n",
        )
        .emit(roundhouse::project::BuildTarget::Ruby);
    assert!(errors.iter().any(|e| e.contains("Outer::Inner::X")), "{errors:?}");
}

/// A `class << self` body's own `X = 2` is the singleton's, beside the class's conditional `X = 1`: both are kept.
/// Plain Ruby answers `[1, 1, 2]` for the reads below.
#[test]
fn a_singleton_constant_of_the_same_name_keeps_the_class_s_conditional_one() {
    let run = app()
        .write(
            "app/models/duo.rb",
            "class Duo\n  X = 1 unless defined?(X)\n\n  class << self\n    X = 2\n\n    def own\n      X\n    end\n  end\n\n  def self.x\n    X\n  end\nend\n",
        )
        .run_ruby("got = [Duo.x, Duo::X, Duo.own]\nraise got.inspect unless got == [1, 1, 2]\nputs \"scopes passed\"\n");
    run.assert_passes();
    assert!(run.stdout.contains("scopes passed"), "{}", run.stdout);
}
