# frozen_string_literal: true
# The shared `ActionView::ViewHelpers.sanitize_to_id` (view_helpers_ext.rb) as Rails spells it:
# `delete("]")` and one `tr` over the characters outside [-a-zA-Z0-9:.], where the shared walk
# adds two new Strings per character, and a POST of a message renders controls whose names cost
# about 210 of them. The answer is the walk's: its characters, in UTF-8. A value that is not a
# String in a valid, ASCII-compatible encoding takes the walk, kept as `sanitize_to_id_walk`.
# Loaded after view_helpers_ext.rb.
module ActionView
  module ViewHelpers
    class << self
      alias_method :sanitize_to_id_walk, :sanitize_to_id
    end

    def self.sanitize_to_id(name)
      unless name.instance_of?(String) && name.encoding.ascii_compatible? && name.valid_encoding?
        return sanitize_to_id_walk(name)
      end
      name.delete("]").tr("^-a-zA-Z0-9:.", "_").force_encoding(Encoding::UTF_8)
    end
  end
end
