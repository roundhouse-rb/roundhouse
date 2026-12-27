# frozen_string_literal: true
# CRuby-only ActionView url_for: the polymorphic-record url form.
#
# `form_with url: comment` (lobsters' commentbox) resolves its action
# from the RECORD — /comments for a new record, /comments/:to_param for
# a persisted one. Strings pass through untouched, so the same call
# site serves both spellings. Overlay, not shared runtime: the is_a?
# dispatch on an untyped target is the shape the typed runtime refuses.
module ActionView
  module ViewHelpers
    class << self
      alias_method :_rh_shared_url_for, :url_for if method_defined?(:url_for) && !method_defined?(:_rh_shared_url_for)
    end

    def self.url_for(target)
      return "" if target.nil?
      return target if target.is_a?(String)
      if target.is_a?(Symbol) || target.is_a?(Array)
        return _rh_shared_url_for(target) if respond_to?(:_rh_shared_url_for)
      end
      if target.respond_to?(:persisted?) && target.respond_to?(:to_param) && target.class.respond_to?(:table_name)
        base = "/" + target.class.table_name
        return target.persisted? ? "#{base}/#{target.to_param}" : base
      end
      return _rh_shared_url_for(target) if respond_to?(:_rh_shared_url_for)
      target.to_s
    end
  end
end
