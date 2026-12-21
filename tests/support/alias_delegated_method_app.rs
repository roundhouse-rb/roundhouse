//! The app behind the alias-of-a-forwarder contract: `alias find_each each`
//! after `delegate :each, :size, :fetch, to: :items` (active_hash's
//! `Relation`). Ruby's alias copies the forwarder in force at its line, so
//! the alias forwards too: to `left` where a later `delegate :size` moves
//! `size` to `right`, and with the arguments the alias is itself called with. Plain Ruby with ActiveSupport passes the probe. Shared by
//! the Ruby lane (emit_and_run) and the Spinel lane (spinel_toolchain).

use super::emit_and_run;

pub const SCRIPT: &str = r#"bag = Bag.new([1, 2, 3])
doubled = []
bag.find_each { |x| doubled << x * 2 }
pair = Pair.new([1], [1, 2])
got = [doubled, bag.count_all, bag.map { |x| x + 1 }, bag.second, pair.left_size, pair.size]
raise got.inspect unless got == [[2, 4, 6], 3, [2, 3, 4], 2, 1, 2]
puts "probe passed"
"#;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/bag.rb", r#"class Bag
  include Enumerable

  delegate :each, :size, :fetch, to: :items

  alias find_each each
  alias count_all size
  alias get fetch

  attr_reader :items

  def initialize(items)
    @items = items
  end

  def second
    get(1)
  end
end

class Pair
  delegate :size, to: :left
  alias left_size size
  delegate :size, to: :right

  attr_reader :left, :right

  def initialize(left, right)
    @left = left
    @right = right
  end
end
"#)
}
