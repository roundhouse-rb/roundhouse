# frozen_string_literal: true
# ActiveRecord::Type::String and Type::Integer. Boolean stays on the
# cast lowerer (`ActiveSupport.cast_boolean`); this file does not
# define it. A cast answers nil for a blank value and the typed value
# otherwise. `deserialize` casts the same way.
module ActiveRecord
  module Type
    # What `type_for_attribute` answers: the column's type name, and
    # whether the attribute is `serialize …, coder: JSON`'s.
    class Value
      attr_reader :type

      def initialize(type, json_coder = false)
        @type = type
        @json_coder = json_coder
      end

      def serialize(value)
        return value unless @json_coder || @type == :json
        return nil if value.nil?
        ActiveSupport::JSON.encode_without_escape(value)
      end
    end

    class String
      def cast(value)
        return nil if value.nil?
        return "t" if value == true
        return "f" if value == false
        value.to_s
      end

      def deserialize(value)
        cast(value)
      end
    end

    class Integer
      # An Integer returns first, as in `ActiveSupport.cast_integer`: it is
      # never nil, `true` or `false`, and comparing an Integer with `true`
      # or `false` is a YJIT side exit on every call.
      def cast(value)
        return value if value.is_a?(::Integer)
        return nil if value.nil?
        return 1 if value == true
        return 0 if value == false
        # `::String`: this module also defines `Type::String`, and a bare
        # `String` constant resolves to that class.
        if value.is_a?(::String)
          return nil if value.strip.empty?
          return value.to_i
        end
        return nil unless value.respond_to?(:to_i)
        value.to_i
      end

      def deserialize(value)
        cast(value)
      end
    end
  end
end
