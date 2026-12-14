# frozen_string_literal: true
require_relative "../test_helper"

# Direct unit tests for `runtime/ruby/active_record/connection_pool.rb`.
# A checkout hands out the handle checked in last, as Rails' pool does
# (ConnectionPool::Queue removes with `@queue.pop`): one request after
# another runs on the same SQLite connection, whose page cache is likely
# still valid, instead of on the one used longest ago, which another
# connection's write in between can have made start cold.
class ConnectionPoolTest < Minitest::Test
  def pool_of(size)
    n = 0
    ActiveRecord::ConnectionAdapters::ConnectionPool.new(size) { n += 1 }
  end

  def test_the_next_request_gets_the_handle_the_last_one_returned
    pool = pool_of(3)
    first = pool.checkout
    pool.checkin(first)
    # `free[0]` is the handle that goes out next; the database's work
    # outside a request reads it there too.
    assert_same first, pool.free[0]
    assert_equal first, pool.checkout
  end

  def test_handles_come_back_in_the_reverse_order_of_their_return
    pool = pool_of(3)
    a = pool.checkout
    b = pool.checkout
    pool.checkin(a)
    pool.checkin(b)
    assert_equal [b, a], [pool.checkout, pool.checkout]
    assert_equal 1, pool.available_count
  end
end
