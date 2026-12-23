# frozen_string_literal: true

# Stands in for globalid's test/helper.rb, which loads the gem and ActiveSupport.

require "forwardable"
require "json"
# The emitted tree's own copy; its boot leaves it to the tree's test helper.
require File.join(File.dirname(ActiveSupport::Duration.instance_method(:from_now).source_location[0]), "active_support_testing_time_helpers")

# Not things the emitted tree lacks: a compiled app's own `1.hour`, `date.end_of_day` and `include ActiveModel::Model`
# are lowered, and these files are not compiled.
class Numeric
  def second = ActiveSupport::Duration.seconds(self)
  def minutes = ActiveSupport::Duration.minutes(self)
  def hours = ActiveSupport::Duration.hours(self)
  def days = ActiveSupport::Duration.days(self)
  def years = ActiveSupport::Duration.years(self)
  alias seconds second
  alias hour hours
  alias day days
  alias year years
end

class Date
  def end_of_day = ActiveSupport.end_of_day(to_time)
end

module ActiveModel
  module Model
    def initialize(attributes = {})
      attributes.each { |name, value| public_send(:"#{name}=", value) }
    end
  end
end

module ActiveSupport
  remove_const(:TestCase) if const_defined?(:TestCase, false)

  class TestCase < Minitest::Test
    include ActiveSupport::Testing::TimeHelpers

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

    def assert_nothing_raised(*) = yield.tap { self.assertions += 1 }

    # The runtime's deprecators write one line to stderr, and have no behavior list to swap as Rails' do.
    def assert_deprecated(_match, deprecator)
      result = nil
      _out, err = capture_io { result = yield }
      assert_includes err, "DEPRECATION WARNING: ", "expected #{deprecator.gem_name}'s deprecator to warn"
      result
    end
  end
end

require "models/person"
require "models/person_model"
require "models/composite_primary_key_model"

GlobalID.app = "bcx"

SERIALIZER = JSON
# Rails' flag is off until an app's `load_defaults` turns it on, and the gem's tests boot no app.
ActiveSupport::Messages::Metadata.use_message_serializer_for_metadata = false
VERIFIER = ActiveSupport::MessageVerifier.new("muchSECRETsoHIDDEN", serializer: SERIALIZER)
SignedGlobalID.verifier = VERIFIER
# The gem's tests boot no app, whose Railtie would set a month.
SignedGlobalID.expires_in = nil
