//! The Ruby half of `support/local_object_defs_app.rs`.

use super::local_object_defs_app::{app, script};

#[test]
fn a_method_of_one_object_answers_as_ruby() {
    let run = app().run_ruby(&script());
    run.assert_passes();
    assert!(run.stdout.contains("object methods passed"), "{}", run.stdout);
}

/// What a lambda beside the object would answer otherwise keeps the report.
#[test]
fn a_method_the_object_may_be_asked_elsewhere_is_reported() {
    for body in [
        // Called through another name, by the program's other code, or by Ruby.
        "left = {}\n    def left.mark = 1\n    other = left\n    other.mark",
        "left = {}\n    def left.mark = 1\n    left.send(:mark)",
        "left = {}\n    def left.to_s = \"mine\"\n    \"#{left}\"",
        "left = {}\n    def left.weigh = 1\n    Scales.of(left)",
        "left = {}\n    def left.mark = 1\n    left.public_send(\"mark\")",
        "left = {}\n    def left.to_int = 7\n    Integer(left)",
        // As the last statement, it answers `:mark`.
        "left = {}\n    def left.mark = 1",
        // Two lambdas of one name, and one a parameter would hide.
        "left = {}\n    def left.up? = 1\n    def left.up_p = 2\n    [left.up?, left.up_p]",
        "left = {}\n    def left.one = 1\n    def left.two(rh_left_one) = one\n    left.two(3)",
        // Another `self`, a method only the object may call, and one of Kernel's name.
        "left = []\n    def left.total = [1, 2].instance_eval { size }\n    left.total",
        "left = Scales.new\n    def left.mark = secret\n    left.mark",
        "left = {}\n    def left.format(x) = x\n    def left.mark = format(1)\n    left.mark",
        "left = 1\n    def left.mark = 2\n    left.mark",
        "left = {}\n    def left.mark = 1\n    [left.mark, defined?(left.mark)]",
        "left = {}.freeze\n    def left.mark = 1\n    left.mark",
        "left = {}\n    left.freeze\n    def left.mark = 1\n    left.mark",
        "left = {}\n    def left.mark = later\n    def left.later = 2\n    left.mark",
        // The name a lambda would take is asked for here.
        "left = {}\n    def left.mark = 1\n    [left.mark, rh_left_mark]",
        // Not the object the method was defined on.
        "left = {}\n    def left.mark = 1\n    left = {}\n    left.mark",
        "left = {}\n    left.mark if left.any?\n    def left.mark = 1\n    left.mark",
        "left = {}\n    if left.empty?\n      def left.mark = 1\n    end\n    left.mark",
        // The object's own variable.
        "left = {}\n    def left.mark = @mark ||= 1\n    left.mark",
        "left = {}\n    def left.mark = yield\n    left.mark { 1 }",
    ] {
        let (_tree, errors) = app()
            .write("app/models/scales.rb", "class Scales\n  def self.of(thing) = thing.weigh\n  private def secret = 5\nend\n")
            .write("app/models/odd.rb", &format!("class Odd\n  def self.asked\n    {body}\n  end\nend\n"))
            .emit(roundhouse::project::BuildTarget::Ruby);
        // The one the body is about, where another beside it is refused for a reason of its own.
        let name = ["up_p", "one", "to_int", "to_s", "total", "weigh"].into_iter().find(|n| body.contains(&format!("def left.{n}"))).unwrap_or("mark");
        assert!(errors.iter().any(|e| e.contains(&format!("`def {name}` nested"))), "{body}: {errors:#?}");
    }
}
