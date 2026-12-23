# frozen_string_literal: true

# Stands in for activesupport/test/abstract_unit.rb, which loads the gem itself.

# Not something the emitted tree lacks: a compiled app's own `to_d` is lowered, and these files are not compiled.
require "bigdecimal/util"

# The app's boot sets one. Active Support's own tests run with none, and `Date.tomorrow` is then the machine's.
ActiveSupport::DEFAULT_ZONE.clear

module ActiveSupport
  remove_const(:TestCase) if const_defined?(:TestCase, false)

  class TestCase < Minitest::Test
    class << self
      def test(name, &block) = define_method("test_#{name.gsub(/\s+/, "_")}", &block)
      def setup(&block) = setup_blocks << block
      def teardown(&block) = teardown_blocks << block
      def setup_blocks = @setup_blocks ||= []
      def teardown_blocks = @teardown_blocks ||= []
    end

    def before_setup
      super
      self.class.setup_blocks.each { |b| instance_exec(&b) }
    end

    def after_teardown
      self.class.teardown_blocks.reverse_each { |b| instance_exec(&b) }
      super
    end

    alias assert_raise assert_raises
    alias assert_not_equal refute_equal
    alias assert_not_nil refute_nil
    alias assert_not_same refute_same
    alias assert_not_includes refute_includes
    alias assert_not_empty refute_empty
    alias assert_not_predicate refute_predicate
    alias assert_not_respond_to refute_respond_to
    alias assert_not_kind_of refute_kind_of
    alias assert_not_operator refute_operator
    alias assert_no_match refute_match

    def assert_not(value, message = nil) = assert(!value, message)
    def assert_nothing_raised(*) = yield.tap { self.assertions += 1 }
  end
end
