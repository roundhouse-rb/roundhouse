# frozen_string_literal: true
# `Turbo::Broadcastable` (turbo-rails 2.0.23), for a record and for a class that includes it: what a broadcast says of its
# target and what it renders where the call leaves them out. An app's own call that names both is lowered to the runtime's
# `Broadcasts` and never comes here.
module Turbo
  module Broadcastable
    module ClassMethods
      def broadcast_target_default
        model_name.plural
      end

      def suppressing_turbo_broadcasts
        before = Thread.current[:__rh_suppressing_turbo_broadcasts]
        Thread.current[:__rh_suppressing_turbo_broadcasts] = true
        yield
      ensure
        Thread.current[:__rh_suppressing_turbo_broadcasts] = before
      end

      def suppressed_turbo_broadcasts?
        Thread.current[:__rh_suppressing_turbo_broadcasts] == true
      end

      # The name `broadcasts_refreshes`' callbacks ask by (runtime/ruby/active_record/base.rb).
      def suppressing_turbo_broadcasts?
        suppressed_turbo_broadcasts?
      end
    end

    def self.included(base)
      base.extend(ClassMethods)
    end

    def suppressed_turbo_broadcasts?
      self.class.suppressed_turbo_broadcasts?
    end

    def broadcast_replace_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_replace_to, streamables, broadcast_options(rendering, self))
    end

    def broadcast_replace(**rendering)
      broadcast_replace_to(self, **rendering)
    end

    def broadcast_replace_later_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_replace_later_to, streamables, broadcast_options(rendering, self))
    end

    def broadcast_replace_later(**rendering)
      broadcast_replace_later_to(self, **rendering)
    end

    def broadcast_update_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_update_to, streamables, broadcast_options(rendering, self))
    end

    def broadcast_update(**rendering)
      broadcast_update_to(self, **rendering)
    end

    def broadcast_update_later_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_update_later_to, streamables, broadcast_options(rendering, self))
    end

    def broadcast_update_later(**rendering)
      broadcast_update_later_to(self, **rendering)
    end

    def broadcast_append_to(*streamables, target: broadcast_target_default, **rendering)
      turbo_broadcast(:broadcast_append_to, streamables, broadcast_options(rendering, target))
    end

    def broadcast_append(target: broadcast_target_default, **rendering)
      broadcast_append_to(self, target: target, **rendering)
    end

    def broadcast_append_later_to(*streamables, target: broadcast_target_default, **rendering)
      turbo_broadcast(:broadcast_append_later_to, streamables, broadcast_options(rendering, target))
    end

    def broadcast_append_later(target: broadcast_target_default, **rendering)
      broadcast_append_later_to(self, target: target, **rendering)
    end

    def broadcast_prepend_to(*streamables, target: broadcast_target_default, **rendering)
      turbo_broadcast(:broadcast_prepend_to, streamables, broadcast_options(rendering, target))
    end

    def broadcast_prepend(target: broadcast_target_default, **rendering)
      broadcast_prepend_to(self, target: target, **rendering)
    end

    def broadcast_prepend_later_to(*streamables, target: broadcast_target_default, **rendering)
      turbo_broadcast(:broadcast_prepend_later_to, streamables, broadcast_options(rendering, target))
    end

    def broadcast_prepend_later(target: broadcast_target_default, **rendering)
      broadcast_prepend_later_to(self, target: target, **rendering)
    end

    def broadcast_before_to(*streamables, target: nil, targets: nil, **rendering)
      raise ArgumentError, "at least one of target or targets is required" unless target || targets
      turbo_broadcast(:broadcast_before_to, streamables, broadcast_options(rendering.merge(target: target, targets: targets), nil))
    end

    def broadcast_after_to(*streamables, target: nil, targets: nil, **rendering)
      raise ArgumentError, "at least one of target or targets is required" unless target || targets
      turbo_broadcast(:broadcast_after_to, streamables, broadcast_options(rendering.merge(target: target, targets: targets), nil))
    end

    def broadcast_remove_to(*streamables, target: self, **rendering)
      # Not `broadcast_options`: a remove renders nothing, and the partial may read what is gone.
      rendering = rendering.merge(target: target) unless rendering.key?(:targets)
      turbo_broadcast(:broadcast_remove_to, streamables, rendering)
    end

    def broadcast_remove(**rendering)
      broadcast_remove_to(self, **rendering)
    end

    def broadcast_action_to(*streamables, action:, target: broadcast_target_default, attributes: {}, **rendering)
      turbo_broadcast(:broadcast_action_to, streamables, broadcast_options(rendering, target).merge(action: action, attributes: attributes))
    end

    def broadcast_action(action, target: broadcast_target_default, attributes: {}, **rendering)
      broadcast_action_to(self, action: action, target: target, attributes: attributes, **rendering)
    end

    def broadcast_action_later_to(*streamables, action:, target: broadcast_target_default, attributes: {}, **rendering)
      turbo_broadcast(:broadcast_action_later_to, streamables, broadcast_options(rendering, target).merge(action: action, attributes: attributes))
    end

    def broadcast_action_later(action:, target: broadcast_target_default, attributes: {}, **rendering)
      broadcast_action_later_to(self, action: action, target: target, attributes: attributes, **rendering)
    end

    def broadcast_render_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_render_to, streamables, broadcast_options(rendering, self))
    end

    def broadcast_render(**rendering)
      broadcast_render_to(self, **rendering)
    end

    def broadcast_render_later_to(*streamables, **rendering)
      turbo_broadcast(:broadcast_render_later_to, streamables, broadcast_options(rendering, broadcast_target_default))
    end

    def broadcast_render_later(**rendering)
      broadcast_render_later_to(self, **rendering)
    end

    def broadcast_refresh_to(*streamables, **attributes)
      turbo_broadcast(:broadcast_refresh_to, streamables, attributes)
    end

    def broadcast_refresh(**attributes)
      broadcast_refresh_to(self, **attributes)
    end

    def broadcast_refresh_later_to(*streamables, **attributes)
      turbo_broadcast(:broadcast_refresh_later_to, streamables, attributes)
    end

    def broadcast_refresh_later(**attributes)
      broadcast_refresh_later_to(self, **attributes)
    end

    private

    def broadcast_target_default
      self.class.broadcast_target_default
    end

    def turbo_broadcast(name, streamables, options)
      return nil if suppressed_turbo_broadcasts?
      Turbo::StreamsChannel.public_send(name, *streamables, **options)
    end

    def broadcast_options(rendering, target)
      # Not worked out for a broadcast that is not sent: a record may have no partial.
      return rendering if suppressed_turbo_broadcasts?
      options = rendering.dup
      options[:target] = target unless options.key?(:target) || options.key?(:targets)
      options[:locals] = { self.class.model_name.element.to_sym => self }.merge(options[:locals] || {})
      # `content:` too, which Rails takes as text for the template.
      return options if options[:html] || options[:partial] || !options[:content].nil?
      if options[:template] || options[:renderable]
        options[:layout] = false
      elsif options.delete(:render) != false
        options[:partial] = to_partial_path
      end
      options
    end
  end
end
