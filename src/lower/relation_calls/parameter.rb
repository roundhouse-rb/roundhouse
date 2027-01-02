# ActiveSupport presence over the JSON values accepted by a typed request.
# Unicode White_Space is consistent across the target regexp engines.
class QueryParameter
  def self.present?(value)
    if value.is_a?(String)
      !/\A[\p{Z}\t-\r\u0085]*\z/.match?(value)
    elsif value.is_a?(Array) || value.is_a?(Hash)
      !value.empty?
    else
      !value.nil? && value != false
    end
  end
end
