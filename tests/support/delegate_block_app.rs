//! A delegate that replaces one of Enumerable's block-taking methods forwards the block, as Rails' `delegate` does:
//! lobsters' `CommentVoteHydrator` delegates `any?` to its comments and the comments page calls it with a block from
//! the controller. The forwarder dropped the block, so `any? { … }` answered whether there were any comments at all.
//! Shared by `emit_and_run::delegate_block` (ruby) and `spinel_toolchain::delegate_block` (the Spinel lane).

use super::emit_and_run;

pub const TEST: &str = "test/models/bag_test.rb";

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write(
            "app/models/bag.rb",
            "class Bag\n  include Enumerable\n\n  delegate :any?, :count, to: :@items\n\n  def initialize(items)\n    @items = items\n  end\n\n  def each\n    @items.each { |i| yield i * 10 }\n  end\nend\n",
        )
        .write(
            "app/models/tally.rb",
            "class Tally\n  include Enumerable\n\n  delegate :count, to: :@items\n\n  def initialize(items)\n    @items = items\n  end\n\n  def each\n    @items.each { |i| yield i * 10 }\n  end\n\n  def twos\n    count(2)\n  end\nend\n",
        )
        .write(
            TEST,
            r#"require "test_helper"

class BagTest < ActiveSupport::TestCase
  test "a delegated Enumerable method takes the caller's block" do
    bag = Bag.new([1, 2, 3])
    assert_equal false, bag.any? { |i| i > 20 }
    assert_equal true, bag.any? { |i| i > 2 }
    assert_equal 2, bag.count { |i| i > 1 }
    assert_equal 3, bag.count
    assert_equal 2, Tally.new([2, 2, 3]).twos
  end
end
"#,
        )
}
