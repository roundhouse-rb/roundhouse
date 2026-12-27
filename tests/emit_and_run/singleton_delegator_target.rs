//! A singleton `def_delegators` forwards with the parameters of the class of
//! the class body's last `Const.new` assignment to the ivar.

use super::emit_and_run;

#[test]
fn a_delegator_takes_its_parameters_from_the_last_assignment() {
    let holder = |name: &str, body: &str| {
        format!("require \"forwardable\"\n\nclass {name}\n  class << self\n    extend Forwardable\n    def_delegators :@target, :go\n  end\n\n{body}end\n")
    };
    let run = emit_and_run::empty_app()
        .write("app/services/old_target.rb", "class OldTarget\n  def go = \"old\"\nend\n")
        .write("app/services/new_target.rb", "class NewTarget\n  def go(x) = \"new #{x}\"\nend\n")
        .write("app/models/concerns/carries_old.rb", "module CarriesOld\n  extend ActiveSupport::Concern\n\n  included do\n    @target = OldTarget.new\n  end\nend\n")
        .write("app/services/concern_first.rb", &holder("ConcernFirst", "  include CarriesOld\n  @target = NewTarget.new\n"))
        .write("app/services/concern_last.rb", &holder("ConcernLast", "  @target = NewTarget.new\n  include CarriesOld\n"))
        .write("app/services/written_twice.rb", &holder("WrittenTwice", "  @target = OldTarget.new\n  @target = NewTarget.new\n"))
        .run_ruby(
            "got = [ConcernFirst.go(1), ConcernLast.go, WrittenTwice.go(2)]\nraise got.inspect unless got == [\"new 1\", \"old\", \"new 2\"]\nputs \"passed\"\n",
        );
    run.assert_passes();
}
