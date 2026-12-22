use super::emit_and_run;

// A plain class beside the blog's models: class and instance methods
// with and without parameters, none of them a framework constant's.
const GREETER: &str = r#"class Greeter
  def self.boom
    raise "boom"
  end

  def self.answer_boom
    raise "answer"
  end

  def self.current
    Greeter.new("real")
  end

  def initialize(name)
    @name = name
  end

  def name
    @name
  end

  def greet(who)
    "hello " + who + " from " + @name
  end

  def pair(a, b)
    a + b
  end
end
"#;

const TEST: &str = r#"require "test_helper"

class GreeterTest < ActiveSupport::TestCase
  test "a class method answers the stubbed value" do
    fake = Greeter.new("fake")
    Greeter.stubs(:current).returns(fake)
    assert_equal "fake", Greeter.current.name
  end

  test "answers depend on the arguments" do
    greeter = Greeter.new("x")
    greeter.stubs(:greet).with("ann").returns("hi ann")
    greeter.stubs(:greet).with("bob").returns("hi bob")
    assert_equal "hi ann", greeter.greet("ann")
    assert_equal "hi bob", greeter.greet("bob")
  end

  test "the newest matching stub answers" do
    greeter = Greeter.new("x")
    greeter.stubs(:greet).with(anything).returns("any")
    greeter.stubs(:greet).with("ann").returns("ann")
    assert_equal "ann", greeter.greet("ann")
    assert_equal "any", greeter.greet("bob")
  end

  test "only the stubbed object answers" do
    greeter = Greeter.new("x")
    other = Greeter.new("y")
    greeter.stubs(:name).returns("stubbed")
    assert_equal "stubbed", greeter.name
    assert_equal "y", other.name
  end

  test "any instance answers" do
    Greeter.any_instance.stubs(:name).returns("everyone")
    assert_equal "everyone", Greeter.new("z").name
  end

  test "an expectation counts its calls" do
    Greeter.expects(:current).twice.returns(Greeter.new("c"))
    Greeter.current
    Greeter.current
  end

  test "a local assigned twice still answers its stub" do
    g = Greeter.new("first")
    g = Greeter.new("second")
    g.stubs(:name).returns("stubbed")
    assert_equal "stubbed", g.name
  end

  test "a spent expectation gives way to the older stub" do
    greeter = Greeter.new("x")
    greeter.stubs(:greet).returns("stub")
    greeter.expects(:greet).once.returns("once")
    assert_equal "once", greeter.greet("a")
    assert_equal "stub", greeter.greet("b")
  end

  test "a never expectation is met when nothing calls it" do
    greeter = Greeter.new("x")
    greeter.stubs(:greet).returns("stub")
    greeter.expects(:greet).never
    assert_equal "x", greeter.name
  end

  test "a bare stub filed after a returning one wins" do
    article = Article.new(title: "t", body: "a body long enough")
    article.stubs(:label).returns("old")
    article.stubs(:label)
    assert_nil article.label
  end

  test "a returning stub filed after a bare one wins" do
    article = Article.new(title: "t", body: "a body long enough")
    article.stubs(:label)
    article.stubs(:label).returns("new")
    assert_equal "new", article.label
  end

  test "a stub whose receiver raises files nothing" do
    begin
      Article.new(title: Greeter.boom).stubs(:label).returns("x")
    rescue RuntimeError
      nil
    end
    article = Article.new(title: "t", body: "a body long enough")
    assert_equal "t", article.label
  end

  test "a chain's arguments raise in the chain's order" do
    message = nil
    begin
      Greeter.expects(:current).times(Greeter.boom).returns(Greeter.answer_boom)
    rescue RuntimeError => e
      message = e.message
    end
    assert_equal "boom", message
    # Filed at `expects`, before the count raised: once, with no answer, as Mocha leaves it.
    assert_nil Greeter.current
  end

  test "a raises after a count that raised is not applied" do
    begin
      Greeter.expects(:current).times(Greeter.boom).raises(RuntimeError)
    rescue RuntimeError
      nil
    end
    assert_nil Greeter.current
  end

  test "a with whose second argument raises leaves the stub unconstrained" do
    greeter = Greeter.new("x")
    begin
      greeter.stubs(:pair).with("a", Greeter.boom)
    rescue RuntimeError
      nil
    end
    assert_nil greeter.pair("x", "y")
  end

  test "a stub whose answer raises stays filed without one" do
    article = Article.new(title: "t", body: "a body long enough")
    begin
      article.stubs(:label).returns(Greeter.answer_boom)
    rescue RuntimeError
      nil
    end
    assert_nil article.label
  end

  test "a stub from an earlier test is gone" do
    assert_equal "real", Greeter.current.name
  end
end
"#;

fn app(test: &str) -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .edit("app/models/article.rb", "class Article < ApplicationRecord\n", "class Article < ApplicationRecord\n  def label\n    title\n  end\n")
        // A model method the app's signatures type, so its stubs take the typed answer slot.
        .write("sig/article_label.rbs", "class Article\n  def label: () -> String?\nend\n")
        .write("sig/greeter_pair.rbs", "class Greeter\n  def pair: (String a, String b) -> String\nend\n")
        .write("app/models/greeter.rb", GREETER)
        .write("test/models/greeter_test.rb", test)
}

#[test]
fn app_method_answers_run_on_ruby() {
    app(TEST).run_test("test/models/greeter_test.rb").assert_passes();
}

// A Range count stays on the bridge, the gem's on the Ruby family (Spinel's bridge raises, so not in `TEST`).
#[test]
fn a_range_count_runs_on_ruby() {
    let test = r#"require "test_helper"

class GreeterRangeTest < ActiveSupport::TestCase
  test "a range of calls is met" do
    Greeter.expects(:current).times(1..2).returns(Greeter.new("r"))
    Greeter.current
  end
end
"#;
    emit_and_run::real_blog()
        .write("app/models/greeter.rb", GREETER)
        .write("test/models/greeter_range_test.rb", test)
        .run_test("test/models/greeter_range_test.rb")
        .assert_passes();
}

// The slots hold nothing an earlier test filed: `MochaSlots.clear!` empties them in setup, after the teardown
// verified the counts, so a guard scans only this test's entries and an earlier test's owners and answers are free.
#[test]
fn the_next_test_starts_with_empty_answer_slots() {
    let test = r#"require "test_helper"

class GreeterSlotTest < ActiveSupport::TestCase
  test "a test files entries" do
    Greeter.stubs(:current).returns(Greeter.new("one"))
    Greeter.any_instance.stubs(:name).returns("all")
    assert_equal "all", Greeter.current.name
  end

  test "the next test starts with no entries" do
    assert MochaSlots.constants.all? { |c| MochaSlots.const_get(c).empty? }
    assert_equal "real", Greeter.current.name
  end
end
"#;
    emit_and_run::real_blog()
        .write("app/models/greeter.rb", GREETER)
        .write("test/models/greeter_slot_test.rb", test)
        .run_test("test/models/greeter_slot_test.rb")
        .assert_passes();
}

// The runner loads the fixtures before `setup`, so a stub cleared only there would still answer the next test's fixture ERB.
#[test]
fn a_stub_does_not_reach_the_next_test_s_fixtures() {
    let test = r#"require "test_helper"

class FixtureStubTest < ActiveSupport::TestCase
  test "a stubs what the fixture reads" do
    Greeter.stubs(:label).returns("stubbed")
    assert_equal "stubbed", Greeter.label
  end

  test "b loads the fixture with the real answer" do
    assert_equal "real label", articles(:one).title
  end
end
"#;
    emit_and_run::real_blog()
        .write("app/models/greeter.rb", "class Greeter\n  def self.label\n    \"real label\"\n  end\nend\n")
        .edit("test/fixtures/articles.yml", "title: Getting Started with Rails", "title: <%= Greeter.label %>")
        .write("test/models/fixture_stub_test.rb", test)
        .run_test("test/models/fixture_stub_test.rb")
        .assert_passes();
}

// `FooBar` and `Foo::Bar` read the same stem, `FOO_BAR`: each method keeps its own slot, so each answers its own stub.
#[test]
fn classes_whose_names_differ_only_in_a_namespace_keep_their_own_slots() {
    let test = r#"require "test_helper"

class StemTest < ActiveSupport::TestCase
  test "each class answers its own stub" do
    FooBar.stubs(:current).returns("one")
    Foo::Bar.stubs(:current).returns("two")
    assert_equal "one", FooBar.current
    assert_equal "two", Foo::Bar.current
  end
end
"#;
    emit_and_run::real_blog()
        .write("app/models/foo_bar.rb", "class FooBar\n  def self.current\n    \"real\"\n  end\nend\n")
        .write("app/models/foo/bar.rb", "module Foo\n  class Bar\n    def self.current\n      \"real\"\n    end\n  end\nend\n")
        .write("test/models/stem_test.rb", test)
        .run_test("test/models/stem_test.rb")
        .assert_passes();
}

// Each of these must fail: an expectation met once instead of twice, a
// call no stub admits, a stub that leaked into another object.
#[test]
fn app_method_answers_fail_where_mocha_does() {
    for (find, replace) in [
        ("    Greeter.current\n    Greeter.current\n", "    Greeter.current\n"),
        ("assert_equal \"hi bob\", greeter.greet(\"bob\")", "greeter.greet(\"zed\")"),
        ("assert_equal \"y\", other.name", "assert_equal \"stubbed\", other.name"),
        // A `.never` answers no call, an older stub's included; a spent `.once` with nothing older is unexpected.
        ("    assert_equal \"x\", greeter.name\n", "    greeter.greet(\"a\")\n"),
        ("    greeter.stubs(:greet).returns(\"stub\")\n    greeter.expects(:greet).once", "    greeter.expects(:greet).once"),
        // ...and the count still fails teardown when the app rescues Exception around the call.
        ("    assert_equal \"x\", greeter.name\n", "    begin\n      greeter.greet(\"a\")\n    rescue Exception\n      nil\n    end\n"),
        ("    greeter.stubs(:greet).returns(\"stub\")\n    greeter.expects(:greet).once.returns(\"once\")\n    assert_equal \"once\", greeter.greet(\"a\")\n    assert_equal \"stub\", greeter.greet(\"b\")\n", "    greeter.expects(:greet).once.returns(\"once\")\n    greeter.greet(\"a\")\n    begin\n      greeter.greet(\"b\")\n    rescue Exception\n      nil\n    end\n"),
        // An app's own `rescue` does not swallow the unexpected invocation, as it does not swallow Mocha's.
        ("assert_equal \"hi bob\", greeter.greet(\"bob\")", "begin\n      greeter.greet(\"zed\")\n    rescue StandardError\n      nil\n    end"),
    ] {
        let run = app(&TEST.replacen(find, replace, 1)).run_test("test/models/greeter_test.rb");
        assert!(run.errors.is_empty(), "{replace}: {:?}", run.errors);
        assert!(!run.program_succeeded(), "`{replace}` passed:\n{}\n{}", run.stdout, run.stderr);
    }
}

// The point: the same stubs inside the Spinel build.
#[test]
#[ignore = "requires spin and spinel on PATH plus SQLite development libraries"]
fn app_method_answers_run_in_the_spinel_build() {
    let (emitted, errors) = app(TEST).emit(roundhouse::project::BuildTarget::Spinel);
    assert!(errors.is_empty(), "{errors:?}");
    let output = std::process::Command::new("spin")
        .args(["test", "test/greeter_test.rb"])
        .current_dir(&*emitted)
        .output()
        .expect("spawn spin");
    std::fs::write(emitted.join("spin-test.stdout"), &output.stdout).unwrap();
    std::fs::write(emitted.join("spin-test.stderr"), &output.stderr).unwrap();
    assert!(
        output.status.success(),
        "spin test failed in {}\n=== stdout ===\n{}\n=== stderr ===\n{}",
        emitted.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
