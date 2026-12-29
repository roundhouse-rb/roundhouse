# frozen_string_literal: true
# `ActionView::RecordIdentifier.dom_id` for the spinel tree — the CRuby
# overlay's `action_view_record_identifier.rb`, whose header says why the
# module lives beside the shared runtime and not in it (targets that
# flatten `ActionView`'s modules emitted two `domId`s). Same delegation,
# same one spelling of the logic: `ViewHelpers.dom_id`.
#
# campfire's `turbo_test_helper` reaches the module by name —
# `ActionView::RecordIdentifier.dom_id(*target)` — to build the DOM id it
# asserts a broadcast was targeted at. Loaded from spinel's boot.rb only,
# after action_controller's chain has defined the shared `dom_id`.
module ActiveRecord
  class Base
    # Written per model by `lower::model_to_library::markers::dom_key_text_source`: the key's text, "" where a part has no value.
    def dom_key_text
      raise NotImplementedError, "dom_key_text must be overridden by subclass"
    end
  end
end

module ActionView
  module ViewHelpers
    # Not the shared one's `persisted?`: Rails goes by the key, which a record given its id, or a destroyed one, still has.
    def self.dom_id(record, suffix = nil)
      key = record.dom_key_text()
      prefix = record.dom_prefix()
      return suffix.nil? ? "new_" + prefix : suffix.to_s + "_" + prefix if key.empty?
      suffix.nil? ? prefix + "_" + key : suffix.to_s + "_" + prefix + "_" + key
    end
  end

  module RecordIdentifier
    def self.dom_id(record, suffix = nil)
      ActionView::ViewHelpers.dom_id(record, suffix)
    end
  end
end
