//! Whose a class is, the app's or a gem's, when a pass took the `include`
//! that alone said which file wrote it.

use super::emit_and_run;
use roundhouse::build_target::BuildTarget;

const GEM: &str = "vendor/bundle/ruby/3.4.0/gems/greetings-1.0/lib";
const MAIN: &str = "require \"greetings/part\"\nmodule Greetings\n  def self.hi = \"hi\"\nend\n";

/// real-blog with the gem `greetings` installed: `Greetings.hi`, which the app calls, and `file`.
fn greetings(file: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("Gemfile.lock", "    debug (1.11.1)\n", "    greetings (1.0)\n    debug (1.11.1)\n")
        .edit("Gemfile.lock", "DEPENDENCIES\n", "DEPENDENCIES\n  greetings\n")
        .write(".bundle/config", "---\nBUNDLE_PATH: \"vendor/bundle\"\n")
        .write(&format!("{GEM}/greetings.rb"), MAIN)
        .write(&format!("{GEM}/greetings/part.rb"), file)
        .write("app/services/uses.rb", "module Uses\n  def self.hi = Greetings.hi\nend\n")
}

/// Whether a Ruby file of the emitted app opens `class_line`.
fn holds(tree: &std::path::Path, class_line: &str) -> bool {
    std::fs::read_dir(tree.join("app/models")).into_iter().flatten().flatten().any(|entry| {
        std::fs::read_to_string(entry.path()).is_ok_and(|text| text.lines().any(|line| line.trim_end() == class_line))
    })
}

const GADGET: &str = "class GreetGadget\n  include ActiveModel::Attributes\n  attribute :n, :integer\nend\n";

// `ActiveModel::Attributes` is dropped once its attributes are methods, which have no file.
#[test]
fn a_gem_class_of_attributes_alone_stays_the_gems() {
    let (ruby, errors) = greetings(GADGET).emit(BuildTarget::Ruby);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(!holds(&ruby, "class GreetGadget"), "the real gem is loaded, and its class is in the Ruby tree too");
    let (spinel, errors) = greetings(GADGET).emit(BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:#?}");
    assert!(!holds(&spinel, "class GreetGadget"), "a gem class the app does not reach is in the Spinel tree");
}

const HOOK: &str = r##"module GreetHook
  module Methods
    def tag = "gem"
  end

  def self.included(base)
    base.instance_eval do
      extend GreetHook::Methods
    end
  end
end
"##;

// The hook's `include` is dropped once `tag` is copied in, and `tag` is written in the gem.
#[test]
fn an_app_module_of_a_gem_hook_alone_stays_the_apps() {
    for target in [BuildTarget::Ruby, BuildTarget::Spinel] {
        let (tree, errors) = greetings(HOOK).write("app/services/parser.rb", "module Parser\n  include GreetHook\nend\n").emit(target);
        assert!(errors.is_empty(), "{errors:#?}");
        assert!(holds(&tree, "module Parser"), "the app's module is missing from the {target:?} tree");
    }
    // CRuby loads the gem itself, from the first of `RUBYLIB` that has it.
    let lib = super::scratch::dir("include_source_gem");
    std::fs::create_dir_all(lib.join("greetings")).unwrap();
    std::fs::write(lib.join("greetings.rb"), MAIN).unwrap();
    std::fs::write(lib.join("greetings/part.rb"), HOOK).unwrap();
    greetings(HOOK)
        .write("app/services/parser.rb", "module Parser\n  include GreetHook\nend\n")
        .run_ruby_env(
            "got = Uses.hi + Parser.tag\nraise got.inspect unless got == \"higem\"\nputs \"ALL OK\"\n",
            &[("RUBYLIB", lib.to_str().unwrap())],
        )
        .assert_passes();
}
