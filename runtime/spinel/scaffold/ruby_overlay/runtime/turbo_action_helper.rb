# frozen_string_literal: true
# `Turbo::Streams::ActionHelper` (turbo-rails 2.0.23): the tag of one stream action, for a class that includes it. A view's
# own `turbo_stream.append` is lowered to its markup and never comes here.
module Turbo
  module Streams
    module StreamName
      # turbo_streams.rb's, with the `to_param` of an object that is no record: a class that includes `Turbo::Broadcastable`.
      def self.stream_name_from(streamables)
        return streamables.map { |streamable| stream_name_from(streamable) }.join(":") if streamables.is_a?(Array)
        return streamables.to_gid_param if streamables.respond_to?(:to_gid_param)
        streamables.respond_to?(:to_param) ? streamables.to_param.to_s : streamables.to_s
      end
    end

    module ActionHelper
      def turbo_stream_action_tag(action, target: nil, targets: nil, template: nil, **attributes)
        name = action.to_s
        inner = name == "remove" || name == "refresh" ? "" : "<template>#{template}</template>"
        attributes = attributes.merge(action: name)
        one = turbo_stream_dom_id(target, "")
        many = one ? nil : turbo_stream_dom_id(targets, "#")
        attributes[:target] = one if one
        attributes[:targets] = many if many
        ActionView::ViewHelpers.content_tag_html(:"turbo-stream", inner, attributes).html_safe
      end

      def turbo_stream_refresh_tag(request_id: Turbo.current_request_id, **attributes)
        turbo_stream_action_tag(:refresh, "request-id": request_id.presence, **attributes)
      end

      private

      # A record or a model class names its element; anything else is the id, or the selector, as given.
      def turbo_stream_dom_id(target, prefix)
        # Not `Array(target)`, which asks a record its `to_a`.
        parts = target.is_a?(Array) ? target : [target]
        return target unless parts.any? { |part| part.is_a?(Class) || part.respond_to?(:to_key) }
        prefix + ActionView::RecordIdentifier.dom_id(*parts)
      end
    end
  end
end
