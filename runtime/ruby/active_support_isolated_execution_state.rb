# frozen_string_literal: true
# `ActiveSupport::IsolatedExecutionState[key]` — a hash private to the
# current thread. Fiber-local, like `Thread.current` itself, and not
# inherited by a thread this one starts.
module ActiveSupport
  module IsolatedExecutionState
    # Separate String-keyed buckets under the single thread-local slot so
    # Spinel's String-keyed Hash never sees a Symbol key, `:foo` and `"foo"`
    # stay distinct, and String keys preserve native Ruby Hash equality
    # across encodings (including UTF-16LE and same-byte non-ASCII strings
    # with different encodings).
    def self.[](key)
      bucket_for(key)[key.to_s]
    end

    def self.[]=(key, value)
      bucket_for(key)[key.to_s] = value
    end

    def self.bucket_for(key)
      bucket(key.is_a?(Symbol) ? "sym" : "str")
    end

    def self.bucket(kind)
      buckets = state
      found = buckets[kind]
      return found unless found.nil?
      fresh = {}
      buckets[kind] = fresh
      fresh
    end

    def self.state
      current = Thread.current[:active_support_isolated_execution_state]
      return current unless current.nil?
      fresh = {}
      Thread.current[:active_support_isolated_execution_state] = fresh
      fresh
    end
  end
end
