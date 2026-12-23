# frozen_string_literal: true
# ActiveSupport's `BigDecimalWithDefaultFormat`: a decimal reads as "19.9", not "0.199e2".
# Shipped to every tree and required from boot only where one loads bigdecimal (`project::write_bundled_requires`).
require "bigdecimal"

class BigDecimal
  alias_method :roundhouse_to_s, :to_s

  def to_s(format = "F")
    roundhouse_to_s(format)
  end

  # Not left to the library: Spinel's calls `to_s`, and Rails' inspect keeps the scientific form.
  def inspect
    roundhouse_to_s
  end
end
