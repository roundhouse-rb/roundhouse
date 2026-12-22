//! `extend self` closing a module body (auto_html's `TagHelper`) makes the defs above it singleton methods as well:
//! Ruby looks a singleton method up when it is called, so where the line stands does not matter. Only the defs
//! below it took the class-method form, and `Helper.shout` was a NoMethodError.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

#[test]
fn a_def_above_a_closing_extend_self_is_called_on_the_module() {
    emit_and_run::real_blog()
        .write(
            "app/models/shouter.rb",
            "module Shouter\n  def shout(text)\n    loud(text) + \"!\"\n  end\n\n  def loud(text)\n    text.upcase\n  end\n  private :loud\n\n  extend self\nend\n",
        )
        .write(
            "test/models/shouter_test.rb",
            r##"require "test_helper"

class ShouterTest < ActiveSupport::TestCase
  test "the module answers its own defs" do
    assert_equal "HI!", Shouter.shout("hi")
  end
end
"##,
        )
        .run_test("test/models/shouter_test.rb")
        .assert_passes();
}

/// `extend self` adds singleton access; it does not take the instance methods away. A class that includes the module
/// still answers the def above the line (and an `alias_method` of it) as an instance method.
#[test]
fn a_def_above_a_closing_extend_self_stays_an_instance_method_of_an_includer() {
    emit_and_run::real_blog()
        .write(
            "app/models/greeter.rb",
            "module Greeter\n  def hello\n    \"hello\"\n  end\n  alias_method :hi, :hello\n\n  extend self\nend\n",
        )
        .write("app/models/polite.rb", "class Polite\n  include Greeter\nend\n")
        .write(
            "test/models/greeter_test.rb",
            r##"require "test_helper"

class GreeterTest < ActiveSupport::TestCase
  test "the module and an includer both answer the def above extend self" do
    assert_equal "hello", Greeter.hello
    assert_equal "hello", Polite.new.hello
    assert_equal "hello", Polite.new.hi
  end
end
"##,
        )
        .run_test("test/models/greeter_test.rb")
        .assert_passes();
}

/// A def redefined above the line answers with its last definition on the module, as on an includer; an alias written
/// after the line answers on the module too.
#[test]
fn extend_self_answers_the_last_def_and_an_alias_written_after_the_line() {
    emit_and_run::real_blog()
        .write(
            "app/models/counter.rb",
            "module Counter\n  def value\n    1\n  end\n\n  def value\n    2\n  end\n\n  def hello\n    \"hello\"\n  end\n\n  extend self\n\n  alias hi hello\nend\n",
        )
        .write("app/models/tallier.rb", "class Tallier\n  include Counter\nend\n")
        .write(
            "test/models/counter_test.rb",
            r##"require "test_helper"

class CounterTest < ActiveSupport::TestCase
  test "the last def and the alias are answered on the module and by an includer" do
    assert_equal 2, Counter.value
    assert_equal 2, Tallier.new.value
    assert_equal "hello", Counter.hi
    assert_equal "hello", Tallier.new.hi
  end
end
"##,
        )
        .run_test("test/models/counter_test.rb")
        .assert_passes();
}


/// Ruby's alias names an instance method: not a `def self.` of the name, and the last `def` where one below the line
/// redefines one above it.
#[test]
fn an_alias_after_extend_self_copies_the_instance_method_in_force() {
    emit_and_run::real_blog()
        .write(
            "app/models/namer.rb",
            "module Namer\n  def hello\n    \"instance\"\n  end\n\n  def self.hello\n    \"singleton\"\n  end\n\n  def again\n    \"old\"\n  end\n\n  extend self\n\n  alias hi hello\n\n  def again\n    \"new\"\n  end\n  alias once_more again\n  alias_method :and_again, :again\nend\n",
        )
        .write("app/models/named.rb", "class Named\n  include Namer\nend\n")
        .write(
            "test/models/namer_test.rb",
            r##"require "test_helper"

class NamerTest < ActiveSupport::TestCase
  test "aliases copy the instance method in force" do
    assert_equal "singleton", Namer.hello
    assert_equal "instance", Namer.hi
    assert_equal "instance", Named.new.hi
    assert_equal "new", Namer.once_more
    assert_equal "new", Namer.and_again
  end
end
"##,
        )
        .run_test("test/models/namer_test.rb")
        .assert_passes();
}

/// An `alias_method` of a def above the line answers on the module, and a `def self.` of the alias's name wins there.
#[test]
fn an_alias_method_above_extend_self_is_called_on_the_module() {
    emit_and_run::real_blog()
        .write(
            "app/models/waver.rb",
            "module Waver\n  def hello\n    \"hello\"\n  end\n  alias_method :hi, :hello\n  alias_method :hey, :hello\n\n  def self.hey\n    \"own\"\n  end\n\n  extend self\nend\n",
        )
        .write("app/models/waving.rb", "class Waving\n  include Waver\nend\n")
        .write(
            "test/models/waver_test.rb",
            r##"require "test_helper"

class WaverTest < ActiveSupport::TestCase
  test "the module answers an alias_method" do
    assert_equal "hello", Waver.hi
    assert_equal "hello", Waving.new.hi
    assert_equal "own", Waver.hey
    assert_equal "hello", Waving.new.hey
  end
end
"##,
        )
        .run_test("test/models/waver_test.rb")
        .assert_passes();
}

/// The accessors are the module's own too, for the defs on either side of the line, and each object keeps its own value.
/// A `def` of a reader's name replaces it.
#[test]
fn extend_self_answers_the_attribute_accessors() {
    emit_and_run::real_blog()
        .write(
            "app/models/keeper.rb",
            "module Keeper\n  attr_accessor :label\n  attr_reader :size\n\n  def size\n    3\n  end\n\n  def above\n    label\n  end\n\n  extend self\n\n  def below\n    label\n  end\nend\n",
        )
        .write("app/models/kept.rb", "class Kept\n  include Keeper\nend\n")
        .write(
            "test/models/keeper_test.rb",
            r##"require "test_helper"

class KeeperTest < ActiveSupport::TestCase
  test "the module answers its accessors" do
    assert_nil Keeper.above
    Keeper.label = "module"
    kept = Kept.new
    kept.label = "object"
    assert_equal "module", Keeper.above
    assert_equal "module", Keeper.below
    assert_equal "object", kept.above
    assert_equal 3, Keeper.size
    assert_equal 3, kept.size
  end
end
"##,
        )
        .run_test("test/models/keeper_test.rb")
        .assert_passes();
}

/// An `attr_*` after a `def` of the same name replaces it, as Ruby's `attr_reader` does: on the module through
/// `extend self` and on an includer alike.
#[test]
fn an_accessor_after_a_def_of_its_name_replaces_it() {
    emit_and_run::real_blog()
        .write(
            "app/models/labeled.rb",
            "module Labeled\n  def title\n    \"def\"\n  end\n  attr_reader :title\n\n  def tag=(value)\n    @tag = \"def\"\n  end\n  attr_writer :tag\n\n  def tag\n    @tag\n  end\n\n  extend self\nend\n",
        )
        .write("app/models/badge.rb", "class Badge\n  include Labeled\nend\n")
        .write(
            "test/models/labeled_test.rb",
            r##"require "test_helper"

class LabeledTest < ActiveSupport::TestCase
  test "the accessor written after the def is the one that answers" do
    assert_nil Labeled.title
    assert_nil Badge.new.title
    Labeled.tag = "set"
    assert_equal "set", Labeled.tag
    badge = Badge.new
    badge.tag = "set"
    assert_equal "set", badge.tag
  end
end
"##,
        )
        .run_test("test/models/labeled_test.rb")
        .assert_passes();
}

/// An alias below `extend self` replaces a def of its name that also stands below the line, on the module as on an
/// includer: the def above the line that calls the name runs the alias.
#[test]
fn an_alias_below_the_line_replaces_a_def_below_it() {
    emit_and_run::real_blog()
        .write(
            "app/models/picker.rb",
            "module Picker\n  def result\n    target\n  end\n\n  def source\n    1\n  end\n\n  extend self\n\n  def target\n    2\n  end\n  alias target source\nend\n",
        )
        .write(
            "test/models/picker_test.rb",
            r##"require "test_helper"

class PickerTest < ActiveSupport::TestCase
  test "the alias written last answers" do
    assert_equal 1, Picker.target
    assert_equal 1, Picker.result
  end
end
"##,
        )
        .run_test("test/models/picker_test.rb")
        .assert_passes();
}

/// A repeated def stays as duplicate evidence, so the reader replaces the last one: the def after it, and an alias of
/// it, answer that def's body, not a stale earlier one.
#[test]
fn an_accessor_between_repeated_defs_leaves_the_last_def_to_an_alias() {
    emit_and_run::real_blog()
        .write(
            "app/models/counter.rb",
            "module Counter\n  def x\n    1\n  end\n\n  def x\n    2\n  end\n  attr_reader :x\n\n  def x\n    3\n  end\n  alias y x\n\n  extend self\nend\n",
        )
        .write(
            "test/models/counter_test.rb",
            r##"require "test_helper"

class CounterTest < ActiveSupport::TestCase
  test "the alias copies the def written last" do
    assert_equal 3, Counter.x
    assert_equal 3, Counter.y
  end
end
"##,
        )
        .run_test("test/models/counter_test.rb")
        .assert_passes();
}

/// `module_function :value` copies the def to the module when it runs, so a reader written after it replaces only the
/// instance method.
#[test]
fn a_reader_after_module_function_leaves_the_module_its_def() {
    emit_and_run::real_blog()
        .write(
            "app/models/seven.rb",
            "module Seven\n  def value\n    7\n  end\n  module_function :value\n  attr_reader :value\nend\n",
        )
        .write("app/models/holder.rb", "class Holder\n  include Seven\n\n  def initialize\n    @value = 8\n  end\nend\n")
        .write(
            "test/models/seven_test.rb",
            r##"require "test_helper"

class SevenTest < ActiveSupport::TestCase
  test "the module keeps the def, the includer reads" do
    assert_equal 7, Seven.value
    assert_equal 8, Holder.new.value
  end
end
"##,
        )
        .run_test("test/models/seven_test.rb")
        .assert_passes();
}

/// A body that sets an ivar is emitted in source order, so a constant between a def and a reader of its name still
/// calls the def: the reader is added after it rather than over it.
#[test]
fn a_constant_between_a_def_and_its_reader_calls_the_def() {
    emit_and_run::real_blog()
        .write(
            "app/models/seeded.rb",
            "module Seeded\n  @seed = 0\n\n  def x\n    7\n  end\n\n  extend self\n\n  BEFORE = x\n  attr_reader :x\nend\n",
        )
        .write(
            "test/models/seeded_test.rb",
            r##"require "test_helper"

class SeededTest < ActiveSupport::TestCase
  test "the constant saw the def, the module answers the reader" do
    assert_equal 7, Seeded::BEFORE
    assert_nil Seeded.x
  end
end
"##,
        )
        .run_test("test/models/seeded_test.rb")
        .assert_passes();
}

/// An alias below the line copies over a def below it only from where it stands: a constant between the two still
/// calls the def.
#[test]
fn a_constant_between_a_promoted_def_and_its_alias_calls_the_def() {
    emit_and_run::real_blog()
        .write(
            "app/models/aimer.rb",
            "module Aimer\n  @seed = 0\n\n  def source\n    1\n  end\n\n  extend self\n\n  def target\n    2\n  end\n\n  BEFORE = target\n  alias target source\nend\n",
        )
        .write(
            "test/models/aimer_test.rb",
            r##"require "test_helper"

class AimerTest < ActiveSupport::TestCase
  test "the constant saw the def, the module answers the alias" do
    assert_equal 2, Aimer::BEFORE
    assert_equal 1, Aimer.target
  end
end
"##,
        )
        .run_test("test/models/aimer_test.rb")
        .assert_passes();
}

/// A reader written after a def below the line answers on the module as well.
#[test]
fn a_reader_after_a_promoted_def_answers_on_the_module() {
    emit_and_run::real_blog()
        .write(
            "app/models/reread.rb",
            "module Reread\n  @seed = 0\n\n  extend self\n\n  def x\n    2\n  end\n  attr_reader :x\nend\n",
        )
        .write(
            "test/models/reread_test.rb",
            r##"require "test_helper"

class RereadTest < ActiveSupport::TestCase
  test "the reader written last answers" do
    assert_nil Reread.x
  end
end
"##,
        )
        .run_test("test/models/reread_test.rb")
        .assert_passes();
}
