# frozen_string_literal: true
module ActiveSupport
  # Not `[]` for a form this does not read, which raises: `Date._parse`, which Rails asks, may find a time there.
  def self.clock_parts(text)
    none = [0]
    none.clear
    s = text.strip
    return none unless s.match?(/\d/)
    m = /\A(?:\d{4}-\d{1,2}-\d{1,2}(?:T|\s+)|T)?(\d{1,2})(?::(\d{1,2})(?::(\d{1,2})(?:[.,](\d+))?)?)?\s*(am|pm|a\.m\.|p\.m\.)?\s*(Z|UTC|GMT|[-+]\d{2}:?\d{2})?\z/i.match(s)
    if m.nil? || (m[2].nil? && !m[6].nil?)
      return none if s.match?(/\A\d{4}(?:-\d{1,2}-\d{1,2}|\d{2})?\z/)
      raise ArgumentError, "unsupported time format: #{text.inspect}"
    end
    hour = m[1].to_i
    half = m[5]
    unless half.nil?
      hour = hour % 12
      hour += 12 if half.downcase.start_with?("p")
    end
    fraction = m[4]
    usec = fraction.nil? ? 0 : "#{fraction}000000"[0, 6].to_i
    zone = m[6]
    return [hour, m[2].to_i, m[3].to_i, usec, 0, 0] if zone.nil?
    sign = zone[0, 1]
    return [hour, m[2].to_i, m[3].to_i, usec, 1, 0] unless sign == "+" || sign == "-"
    digits = zone.delete(":")
    offset = digits[1, 2].to_i * 3600 + digits[3, 2].to_i * 60
    [hour, m[2].to_i, m[3].to_i, usec, 1, sign == "-" ? -offset : offset]
  end
end
