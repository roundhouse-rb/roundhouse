# frozen_string_literal: true
# `ActionView::RecordIdentifier` — where Rails actually DEFINES `dom_id`.
#
# `ActionView::ViewHelpers.dom_id` is our home for it; Rails' is this
# module, which its helpers `include` so a template gets a bare `dom_id`.
# App code that reaches the module BY NAME rather than through a view is
# what needs it — campfire's `turbo_test_helper` writes
#
#   target = ActionView::RecordIdentifier.dom_id(*target)
#
# to build the DOM id it then asserts a broadcast was targeted at.
#
# A DELEGATION rather than a move: Rails has the ownership the other way
# round, and flipping ours to match would rewrite every existing call
# site to buy nothing. One spelling of the logic, and it stays in
# `dom_id`.
#
# WHY THIS IS AN OVERLAY FILE and not `runtime/ruby/`, which is where
# `dom_id` itself lives. That directory prices all nine targets, and the
# ones that have no module system flatten `ActionView`'s modules into a
# single namespace — Kotlin emitted both `domId`s into `ViewHelpers.kt`
# and the build failed with "Conflicting overloads", then "Overload
# resolution ambiguity" at the call site. Nothing outside the ruby family
# names this constant, so the fix is to stop offering it to targets that
# cannot express it. The `Ty::Untyped` ratchet in
# `tests/runtime_src_integration.rs` caught the first version of this
# same change for a different reason; between them the two gates are what
# stop `runtime/ruby/` growing surface it should not carry.
#
# `dom_id` alone: `dom_class` and `RecordIdentifier::JOIN` are the
# module's other exports and no ingested app has named either.
module ActionView
  module ViewHelpers
    # CRuby extension for non-ActiveRecord `ActiveModel::Model` form objects
    # and class arguments passed to `dom_id` / `dom_class` (or `lexxy_editor`
    # input ids): ActiveRecord models synthesize `dom_prefix` and
    # `dom_record_key`, while plain Ruby form objects expose `model_name`,
    # `persisted?`, and `to_key`.
    def self.rh_dom_prefix(record)
      return record.dom_prefix() if record.respond_to?(:dom_prefix)
      klass = record.is_a?(Class) ? record : record.class
      if klass.respond_to?(:model_name)
        mn = klass.model_name
        return mn.param_key.to_s if mn.respond_to?(:param_key)
      end
      name = klass.name.to_s
      if defined?(ActiveSupport::Inflector)
        ActiveSupport::Inflector.underscore(name).tr("/", "_")
      else
        name.gsub("::", "_")
          .gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2')
          .gsub(/([a-z\d])([A-Z])/, '\1_\2')
          .tr("-", "_")
          .downcase
      end
    end

    def self.rh_dom_record_key(record)
      return record.dom_record_key() if record.respond_to?(:dom_record_key)
      if record.respond_to?(:to_key)
        key = record.to_key
        return Array(key).join("_") unless key.nil?
      end
      return record.id.to_s if record.respond_to?(:id) && !record.id.nil?
      nil
    end

    # Not by `persisted?` alone: Rails goes by the key, which a record given its id, or a destroyed one, still has.
    def self.rh_dom_key_or_nil(record)
      saved = record.respond_to?(:persisted?) && record.persisted?
      # `ActiveModel::Conversion`'s key is the id, which a form object may answer with no `to_key` of the runtime's.
      return saved || (record.respond_to?(:id) && record.id) ? rh_dom_record_key(record) : nil unless record.respond_to?(:to_key)
      # Not the runtime's own `to_key`, which has none for a record that is not saved; a model's own is asked.
      if defined?(ActiveRecord::Base) && record.method(:to_key).owner == ActiveRecord::Base
        return rh_dom_record_key(record) if saved
        return record.id.nil? ? nil : record.id.to_s
      end
      key = Array(record.to_key)
      key.empty? || !key.all? ? nil : key.join("_")
    end

    def self.dom_id(record, suffix = nil)
      prefix = rh_dom_prefix(record)
      record_key = record.is_a?(Class) ? nil : rh_dom_key_or_nil(record)
      if record_key.nil?
        suffix.nil? ? "new_#{prefix}" : "#{suffix}_#{prefix}"
      elsif suffix.nil?
        "#{prefix}_#{record_key}"
      else
        "#{suffix}_#{prefix}_#{record_key}"
      end
    end

    def self.dom_class(record, prefix = nil)
      dp = rh_dom_prefix(record)
      prefix.nil? ? dp : "#{prefix}_#{dp}"
    end
  end

  module RecordIdentifier
    def self.dom_id(record, suffix = nil)
      ActionView::ViewHelpers.dom_id(record, suffix)
    end

    def self.dom_class(record, prefix = nil)
      ActionView::ViewHelpers.dom_class(record, prefix)
    end
  end
end
