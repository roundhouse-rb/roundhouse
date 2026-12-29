# frozen_string_literal: true
# A PostgreSQL `hstore` column: `RoundhouseJsonColumn`'s held value over the text PostgreSQL prints for one
# (`"a"=>"1", "b"=>NULL`) where a json column has JSON. Shipped only with an app that has such a column.

module RoundhouseJsonColumn
  # Rails' `OID::Hstore#deserialize`: a Hash of Strings, NULL a nil.
  def self.load_hstore(serialized)
    return nil if serialized.nil?
    HstoreText.new(serialized).to_hash
  end

  # Rails' `OID::Hstore#serialize`: each key and value its `to_s`. What is not a Hash is written as it is, and
  # is an error where it is read or saved, as in Rails.
  def self.dump_hstore(value)
    return nil if value.nil?
    return value.to_s unless value.is_a?(Hash)
    value.map { |key, held| HstoreText.quote(key) + "=>" + HstoreText.quote(held) }.join(", ")
  end

  # The text of a value a record or a bulk write is given: Rails casts it (`Mutable#cast`), so of two keys with one text
  # (`"a"` and `:a`) the last stands, where PostgreSQL keeps the first of a text's.
  def self.cast_hstore(value)
    return dump_hstore(value) unless value.is_a?(Hash)
    pairs = {}
    # (a nil key stays one, which hstore has not: the read raises, as Rails does)
    value.each { |key, held| pairs[key.nil? ? nil : key.to_s] = held }
    dump_hstore(pairs)
  end

  def self.hold_hstore(serialized, held)
    return held if held && held.from.equal?(serialized)
    Held.new(serialized, load_hstore(serialized))
  end

  # Rails' `changed_in_place?` compares the Hashes: another order of the same keys is no change.
  def self.settle_hstore(serialized, held)
    return serialized unless held && held.from.equal?(serialized)
    return serialized if load_hstore(serialized) == held.value
    held.from = dump_hstore(held.value)
  end

  # A saved record's held value: Rails reads the attribute anew from what it wrote, so `false` set in place is
  # "false" and a Symbol key a String. nil has the next read load it.
  def self.reread_hstore(serialized, held)
    return held unless held && held.from.equal?(serialized)
    load_hstore(serialized) == held.value ? held : nil
  end

  # What YAML reads in the text an ERB tag writes into a fixture, as `dump_hstore` writes it: `yes` is true, nothing is
  # nil. `breaks` are the characters that end or change a scalar where the tag stands, beside YAML's line breaks. A text
  # YAML reads as something else (`012`, `10:30`, `:a`, `a: b`) is an error.
  def self.fixture_scalar(text, breaks, quoted, folds_first, folds_last)
    text = text.encoding == Encoding::BINARY ? text.dup.force_encoding(Encoding::UTF_8) : text.encode(Encoding::UTF_8)
    clear = text.valid_encoding? && "#{breaks}\n\r\u0085".each_char.none? { |char| text.include?(char) }
    # (a line separator is folded beside a blank, which may stand outside the tag, and at the ends of a scalar without quotes)
    clear &&= !text.match?(/\s[\u2028\u2029]|[\u2028\u2029]\s/)
    clear &&= !(folds_first && text.match?(/\A[\u2028\u2029]/)) && !(folds_last && text.match?(/[\u2028\u2029]\z/))
    return text if quoted && clear
    if clear
      text = text.strip
      word = text.downcase
      return nil if word == "" || word == "~" || word == "null"
      return "true" if word == "yes" || word == "on" || word == "true"
      return "false" if word == "no" || word == "off" || word == "false"
      return text if text.to_i.to_s == text || text.to_f.to_s == text
      # A Date's or a Time's own text.
      return text if text.match?(/\A[0-9]{4}-[0-9]{2}-[0-9]{2}( ([01][0-9]|2[0-3])(:[0-5][0-9]){2} ([-+][0-9]{4}|UTC))?\z/)
      structure = text.match?(/\A[\[\]{}&*!|>%@`"'#,?]|\A-(\s|\z)|:(\s|\z)|\s#/)
      number = word.match?(/\A[-+]?(0[xb][0-9a-f_,]+|[0-9][0-9_,]*(:[0-5]?[0-9])*(\.[0-9_]*(e[-+][0-9]+)?)?|\.([0-9]+(e[-+][0-9]+)?|inf|nan))\z/)
      dated = text.match?(/\A(:|-?[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}([Tt\s]|\z))/)
      return text unless structure || number || dated
    end
    raise ArgumentError, "An ERB tag in an hstore fixture writes #{text.inspect}, which YAML does not read as that text where the tag stands"
  end

  class HstoreText
    # `"` and `\` are escaped by a `\`; nil is a bare NULL.
    def self.quote(value)
      return "NULL" if value.nil?
      quoted = +"\""
      value.to_s.each_char do |char|
        quoted << "\\" if char == "\"" || char == "\\"
        quoted << char
      end
      quoted << "\""
      quoted
    end

    def initialize(text)
      @text = text
      @chars = text.chars
      @at = 0
    end

    def to_hash
      pairs = {}
      while @at < @chars.length
        key = quoted
        skip("=>")
        if @chars[@at] == "N"
          skip("NULL")
          pairs[key] = nil
        else
          pairs[key] = quoted
        end
        skip(", ") if @at < @chars.length
      end
      pairs
    end

    def quoted
      skip("\"")
      read = +""
      while @at < @chars.length && @chars[@at] != "\""
        @at += 1 if @chars[@at] == "\\"
        read << @chars[@at].to_s
        @at += 1
      end
      skip("\"")
      read
    end

    def skip(expected)
      expected.each_char do |char|
        raise ArgumentError, "Invalid Hstore document: #{@text.inspect}" unless @chars[@at] == char
        @at += 1
      end
      nil
    end
  end
end

# `runtime/active_record`'s, with the type this file adds: Rails' `type_for_attribute("col").serialize`.
module ActiveRecord
  module Type
    class Value
      def serialize(value)
        return RoundhouseJsonColumn.dump_hstore(value) if @type == :hstore
        return value unless @json_coder || @type == :json
        return nil if value.nil?
        ActiveSupport::JSON.encode_without_escape(value)
      end
    end
  end
end
