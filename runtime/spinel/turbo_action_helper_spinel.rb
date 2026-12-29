# frozen_string_literal: true
# `Turbo::Streams::ActionHelper` (turbo-rails 2.0.23) for the spinel tree, required only where the app names it. The CRuby
# overlay's turbo_action_helper.rb is its twin.
module Turbo
  module Streams
    module ActionHelper
      def turbo_stream_action_tag(action, target: nil, targets: nil, template: nil, **attributes)
        name = action.to_s
        out = "<turbo-stream" + ActionView::ViewHelpers.render_attrs(attributes) + " action=\"" + ActionView::ViewHelpers.html_escape(name) + "\""
        if !target.nil?
          out = out + " target=\"" + ActionView::ViewHelpers.html_escape(turbo_stream_dom_id(target, "")) + "\""
        elsif !targets.nil?
          out = out + " targets=\"" + ActionView::ViewHelpers.html_escape(turbo_stream_dom_id(targets, "#")) + "\""
        end
        return ActionView::ViewHelpers.raw(out + "></turbo-stream>") if name == "remove" || name == "refresh"
        ActionView::ViewHelpers.raw(out + "><template>" + template.to_s + "</template></turbo-stream>")
      end

      def turbo_stream_refresh_tag(request_id: nil, **attributes)
        id = request_id ? request_id.to_s : ""
        attributes = { "request-id": id }.merge(attributes) unless id.strip.empty?
        turbo_stream_action_tag("refresh", **attributes)
      end

      private

      def turbo_stream_dom_id(target, prefix)
        if target.is_a?(Array)
          record = target[0]
          raise ArgumentError, "a stream's target is a record and a prefix, or an id" unless record.is_a?(ActiveRecord::Base)
          return prefix + ActionView::ViewHelpers.dom_id(record) if target[1].nil?
          return prefix + ActionView::ViewHelpers.dom_id(record, target[1].to_s.to_sym)
        end
        return prefix + ActionView::ViewHelpers.dom_id(target) if target.is_a?(ActiveRecord::Base)
        # Not its name, which would aim the stream at nothing: the overlay's names a new record's element.
        raise ArgumentError, "a model class is no stream target here" if target.is_a?(Class)
        target.to_s
      end
    end
  end
end
