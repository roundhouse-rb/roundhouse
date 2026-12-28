//! Of the modules a body and its include hooks `extend`, which one answers.
//! Expected values are Ruby's: the last `extend` to run, a repeated one
//! keeping its first place.

use super::emit_and_run;
use emit_and_run::real_blog;

const MARKS: &str = r##"module A
  def tag = "a"
end

module B
  def tag = "b"
end

module HookA
  def self.included(base)
    base.instance_eval do
      extend A
    end
  end
end

module HookB
  def self.included(base)
    base.instance_eval do
      extend B
    end
  end
end

module HookSelf
  def self.included(base)
    base.instance_eval do
      extend A
      extend self
    end
  end
end
"##;

const CARRY: &str = "module Carry\n  extend ActiveSupport::Concern\n  included do\n    extend A\n  end\nend\n";

/// Each `(module, body, what its `tag` answers)`, run in one app.
fn answers(cases: &[(&str, &str, &str)]) {
    let mut app = real_blog()
        .write("app/services/marks.rb", MARKS)
        .write("app/models/concerns/carry.rb", CARRY);
    let mut script = String::from("wrong = []\n");
    for (name, body, tag) in cases {
        let file = format!("app/services/{}.rb", name.to_lowercase());
        app = app.write(&file, &format!("module {name}\n{body}end\n"));
        script.push_str(&format!("wrong << [\"{name}\", {name}.tag] unless {name}.tag == \"{tag}\"\n"));
    }
    script.push_str("raise wrong.inspect unless wrong.empty?\nputs \"ALL OK\"\n");
    app.run_ruby(&script).assert_passes();
}

#[test]
fn a_hooks_extend_runs_at_its_include() {
    answers(&[
        ("Bodyfirst", "  extend A\n  include HookB\n", "b"),
        ("Hookfirst", "  include HookA\n  extend B\n", "b"),
        ("Concernfirst", "  include Carry\n  include HookB\n", "b"),
        ("Hookthenconcern", "  include HookB\n  include Carry\n", "a"),
        ("Repeated", "  extend B\n  include HookA\n  extend B\n", "a"),
    ]);
}

// Ruby includes the last argument first.
#[test]
fn the_first_module_of_one_include_extends_last() {
    answers(&[
        ("Onestatement", "  include HookA, HookB\n", "a"),
        ("Twostatements", "  include HookA\n  include HookB\n", "b"),
    ]);
}

#[test]
fn a_hooks_extend_self_runs_at_its_include() {
    answers(&[
        ("Selflast", "  extend B\n  include HookSelf\n  def tag = \"own\"\n", "own"),
        ("Selffirst", "  include HookSelf\n  extend B\n  def tag = \"own\"\n", "b"),
        ("Selftwice", "  include HookSelf\n  extend B\n  include HookSelf\n  def tag = \"own\"\n", "b"),
    ]);
}

// A copy of its methods would lose what its `super` and its `extended` hook reach.
#[test]
fn an_extend_no_hook_makes_stays_an_extend() {
    let word = "module Word\n  def word = \"w\"\nend\n\nmodule Louder\n  def word = super + \"!\"\nend\n\nmodule Worded\n  def self.extended(base)\n    base.extend Word\n  end\nend\n";
    real_blog()
        .write("app/services/marks.rb", MARKS)
        .write("app/services/words.rb", word)
        .write("app/services/calledsuper.rb", "module Calledsuper\n  include HookA\n  extend Word\n  extend Louder\nend\n")
        .write("app/services/calledback.rb", "module Calledback\n  include HookA\n  extend Worded\nend\n")
        .run_ruby("got = [Calledsuper.word, Calledback.word, Calledback.tag]\nraise got.inspect unless got == %w[w! w a]\n")
        .assert_passes();
}

#[test]
fn a_def_calls_the_method_added_extended_by_then() {
    let marks = "module A\n  def method_added(name)\n    @seen = :a\n  end\nend\n\nmodule B\n  def method_added(name)\n    @seen = :b\n  end\nend\n\nmodule HookA\n  def self.included(base)\n    base.instance_eval do\n      extend A\n    end\n  end\nend\n\nmodule HookB\n  def self.included(base)\n    base.instance_eval do\n      extend B\n    end\n  end\nend\n";
    let seen = "  def self.seen = @seen\nend\n";
    real_blog()
        .write("app/services/marks.rb", marks)
        .write("app/services/extendfirst.rb", &format!("module Extendfirst\n  extend B\n  def work; end\n  include HookA\n{seen}"))
        .write("app/services/hookfirst.rb", &format!("module Hookfirst\n  include HookA\n  def work; end\n  extend B\n{seen}"))
        .run_ruby("got = [Extendfirst.seen, Hookfirst.seen]\nraise got.inspect unless got == %i[b a]\n")
        .assert_passes();
}

// A loop's `include` and `extend` have one span.
#[test]
fn a_loops_extend_runs_after_its_hook() {
    answers(&[("Looped", "  %w[x].each { |x| class_eval \"include HookA; extend B\" }\n", "b")]);
}
