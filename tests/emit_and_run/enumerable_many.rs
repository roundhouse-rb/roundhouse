//! ActiveSupport's `Enumerable#many?` on a class that includes `Enumerable` (mission_control's `IdentifiedElements`,
//! `application.servers.many?`): Rails adds it to the module, so the class answers it, with a block too. It had no
//! method there. `WANT` is what CRuby with ActiveSupport 8.1.4 answers.

use super::emit_and_run;

const BAG: &str = r#"class Bag
  include Enumerable

  def initialize(items)
    @items = items
  end

  def each(&block)
    @items.each(&block)
    self
  end
end

class Pairs
  include Enumerable

  def each
    yield :a, 1
    yield :b, 1
    self
  end
end

module Audit
  module Enumerable
    def many?
      :audit
    end
  end
end

module CustomMany
  def many?
    false
  end
end

class Custom
  include Enumerable
  include CustomMany

  def each
    yield 1
    yield 2
    self
  end
end
"#;

const WANT: &str = "[true, false, true, false, true, false]";

const SCRIPT: &str = r#"got = [Bag.new([1, 2]).many?, Bag.new([1]).many?, Bag.new([1, 2, 3]).many? { |x| x > 1 }, Bag.new([1, 2]).many? { |x| x > 1 }, Pairs.new.many? { |_key, value| value == 1 }, Custom.new.many?]
"#;

fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("lib/bag.rb", BAG)
}

#[test]
fn an_enumerable_class_answers_many_as_active_support_does() {
    app().run_ruby(&format!("{SCRIPT}raise \"many: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"many passed\"\n")).assert_passes();
}

#[test]
#[ignore = "requires the Spinel toolchain"]
fn an_enumerable_class_answers_many_as_active_support_does_on_spinel() {
    app().run_spinel(&format!("{SCRIPT}raise \"many: #{{got.inspect}}\" unless got.inspect == {WANT:?}\nputs \"many passed\"\n")).assert_passes();
}
