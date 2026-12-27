//! A method an `alias` or a class's own `def` puts in place of another, and a macro's accessors beside it.

use super::emit_and_run::real_blog;

const BOX: &str = r####"class Box
  thread_mattr_accessor :mode

  def mode
    :custom
  end

  def foo
    1
  end

  def call_foo
    foo
  end

  private

  def bar
    2
  end

  alias foo bar
end
"####;

const SCRIPT: &str = r####"Box.mode = :fast
raise Box.mode.inspect unless Box.mode == :fast
raise Box.new.mode.inspect unless Box.new.mode == :custom
raise Box.new.call_foo.inspect unless Box.new.call_foo == 2
puts "REPLACED_OK"
"####;

#[test]
fn a_replaced_method_keeps_its_replacement() {
    let run = real_blog().write("app/models/box.rb", BOX).run_ruby(SCRIPT);
    run.assert_passes();
    assert!(run.stdout.contains("REPLACED_OK"), "{}", run.stdout);
}
