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

module ActiveSupport
  # ActiveModel::Type::Decimal's cast, and its integer cast for scale 0; a nil scale is a bare `t.decimal`.
  def self.cast_decimal_column(value, scale)
    return cast_bigint(value) if scale == 0
    number = case value
    when ::BigDecimal, nil then value
    # Not `BigDecimal(value, digits)`: 0 gives the digits the Float prints, as `Float#to_d` does.
    when ::Float then value.finite? ? BigDecimal(value, 0) : BigDecimal(value.to_s)
    when ::Integer then BigDecimal(value)
    when true then BigDecimal(1)
    when false then BigDecimal(0)
    when ::String then value.match?(/\A[[:space:]]*\z/) ? nil : ::BigDecimal.interpret_loosely(value)
    when ::Numeric then BigDecimal(value, 18)
    else numeric_blank?(value) ? nil : ::BigDecimal.interpret_loosely(value.to_s)
    end
    number.nil? || scale.nil? || !number.finite? ? number : number.round(scale)
  end

  def self.numericality_at_scale(raw, value, scale)
    number = numericality_number(raw, value)
    number.is_a?(::Float) && number.finite? ? number.round(scale) : number
  end
end
