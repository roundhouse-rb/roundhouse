# frozen_string_literal: true
require_relative "test_helper"
require_relative "../active_support_notifications"

# `ActiveSupport::Notifications.sql`, which `Db.record_query` calls for
# every statement: with no `sql.active_record` subscriber it publishes to
# nobody, so it builds nothing (no payload Hash, no clock reads, no
# Time); with one, the subscriber still sees each statement, also when it
# subscribed after statements nobody saw.
class ActiveSupportNotificationsSqlTest < Minitest::Test
  def test_a_statement_with_no_sql_subscriber_allocates_nothing
    ActiveSupport::Notifications.refresh_listening
    refute ActiveSupport::Notifications.sql_listening?
    ActiveSupport::Notifications.sql("SELECT 1")
    empty = allocated { 100.times { nil } }
    used = allocated { 100.times { ActiveSupport::Notifications.sql("SELECT 1") } }
    # The harness itself allocates one or two objects either way: fewer than
    # one per statement means nothing per statement.
    assert_operator used - empty, :<, 50, "100 statements allocated #{used} objects, the empty loop #{empty}"
  end

  def allocated
    before = GC.stat(:total_allocated_objects)
    yield
    GC.stat(:total_allocated_objects) - before
  end

  def test_a_sql_subscriber_still_sees_each_statement
    ActiveSupport::Notifications.refresh_listening
    refute ActiveSupport::Notifications.sql_listening?
    ActiveSupport::Notifications.sql("SELECT 1")
    seen = []
    subscriber = ActiveSupport::Notifications.subscribe("sql.active_record") { |*args| seen << args.last[:sql] }
    ActiveSupport::Notifications.sql("SELECT 2")
    ActiveSupport::Notifications.sql("SELECT 3")
    assert_equal ["SELECT 2", "SELECT 3"], seen
  ensure
    ActiveSupport::Notifications.unsubscribe(subscriber) if subscriber
  end

  # Two threads change the subscriptions at once (Rails' Fanout serializes
  # them; this runtime has no lock every target can spell): one unsubscribes
  # the last SQL subscriber and works out that nobody listens, the other
  # subscribes and stores that someone does, then the first stores its
  # answer. The new subscriber still sees each statement.
  def test_a_sql_subscriber_sees_each_statement_after_racing_subscription_changes
    notifications = ActiveSupport::Notifications
    leaving = notifications.subscribe("sql.active_record") { |*| nil }
    notifications.subscribers.delete(leaving)
    nobody = notifications.listening?("sql.active_record")
    seen = []
    joining = notifications.subscribe("sql.active_record") { |*args| seen << args.last[:sql] }
    notifications.instance_variable_set(:@sql_listening, nobody)
    notifications.sql("SELECT 4")
    assert_equal ["SELECT 4"], seen
  ensure
    notifications.unsubscribe(joining) if joining
  end
end
