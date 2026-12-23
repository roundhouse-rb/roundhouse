# frozen_string_literal: true

# minitest 6 moved mocks to a gem of their own; the suite's files use only `stub` with a plain value.
class Object
  def stub(name, value)
    original = method(name)
    define_singleton_method(name) { |*| value }
    yield self
  ensure
    define_singleton_method(name, original)
  end
end
