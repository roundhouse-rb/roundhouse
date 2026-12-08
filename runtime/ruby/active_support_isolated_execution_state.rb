# frozen_string_literal: true
# `ActiveSupport::IsolatedExecutionState[key]` — a hash private to the
# current thread. Fiber-local, like `Thread.current` itself, and not
# inherited by a thread this one starts.
module ActiveSupport
  module IsolatedExecutionState
    # Normalize Symbol and String keys onto one tagged String namespace so
    # Spinel's String-keyed Hash never rejects a Symbol key while keeping
    # `:foo` and `"foo"` distinct as in Rails.
    def self.normalize_key(key)
      key.is_a?(Symbol) ? ":#{key}" : "s:#{key}"
    end

    def self.[](key)
      state[normalize_key(key)]
    end

    def self.[]=(key, value)
      state[normalize_key(key)] = value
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
