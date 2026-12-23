# frozen_string_literal: true
# CRuby-only Turbo::StreamsChannel extensions: multi-streamable `*streamables`
# + `partial:`/`locals:`/`targets:`/`content:` and `_later_to` variants used by
# `Turbo::Broadcastable` instance methods (`broadcast_replace_later_to`, etc.).
module Turbo
  class StreamsChannel
    class << self
      def _cruby_stream_name(streamables)
        return nil if streamables.empty?
        if streamables.length == 1
          only = streamables[0]
          return nil if only.nil? || only == false || (only.is_a?(String) && only.strip.empty?)
          return nil if only.is_a?(Array) && only.empty?
          return only if only.is_a?(String)
          return Turbo::Streams::StreamName.stream_name_from(only)
        end
        Turbo::Streams::StreamName.stream_name_from(streamables)
      end

      def _cruby_render_broadcast_body(html:, content:, partial: nil, template: nil, locals: nil, formats: nil, default_format: nil)
        return content.to_s unless content.nil?
        return html.to_s unless html.nil?
        view_path = !partial.nil? ? partial : template
        return "" if view_path.nil?

        is_partial = !partial.nil?
        path_str = view_path.to_s.sub(%r{\A/+}, "")
        segments = path_str.split("/")
        base = segments.pop.to_s
        base = base.sub(/\A_/, "") if is_partial

        mod = defined?(::Views) ? ::Views : nil
        segments.each do |seg|
          break if mod.nil?
          cname = seg.tr("-", "_").split("_").reject(&:empty?).map { |p| p[0].upcase + p[1..] }.join
          mod = mod.const_defined?(cname, false) ? mod.const_get(cname, false) : nil
        end

        fmt_list = Array(formats).map(&:to_s)
        fmt_list << default_format.to_s if default_format && !fmt_list.include?(default_format.to_s)
        fmt_list << "html" unless fmt_list.include?("html")

        candidates = []
        stems = is_partial ? ["#{base}_partial", base] : [base]
        fmt_list.each do |fmt|
          stems.each do |stem|
            candidates << (fmt == "html" ? stem.to_sym : :"#{stem}_#{fmt}")
          end
        end

        method_name = mod && candidates.find { |cand| mod.respond_to?(cand) }
        unless method_name
          raise NotImplementedError, "broadcast rendering requires a compiled view for #{view_path.inspect}"
        end

        m = mod.method(method_name)
        loc = {}
        (locals || {}).each { |k, v| loc[k.to_s] = v }

        pos_args = []
        kw_args = {}
        pending_opts = []
        m.parameters.each do |kind, pname|
          key = pname.to_s
          case kind
          when :req
            pos_args.concat(pending_opts) unless pending_opts.empty?
            pending_opts.clear
            val = if loc.key?(key)
              loc[key]
            elsif key == "local_assigns"
              locals || {}
            else
              nil
            end
            pos_args << val
          when :opt
            if loc.key?(key)
              pos_args.concat(pending_opts) unless pending_opts.empty?
              pending_opts.clear
              pos_args << loc[key]
            else
              pending_opts << nil
            end
          when :keyreq
            kw_args[pname] = loc.key?(key) ? loc[key] : nil
          when :key
            kw_args[pname] = loc[key] if loc.key?(key)
          when :keyrest
            (locals || {}).each { |lk, lv| kw_args[lk.to_sym] = lv unless kw_args.key?(lk.to_sym) }
          end
        end

        prev_rendering = Thread.current[:view_broadcast_rendering]
        prev_controller = defined?(ActionController::Current) ? ActionController::Current.controller : nil
        prev_req_controller = Thread.current[:view_broadcast_request_controller]
        begin
          if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:begin_broadcast_render)
            ActionView::ViewHelpers.begin_broadcast_render
          else
            Thread.current[:view_broadcast_rendering] = true
          end
          result = kw_args.empty? ? m.call(*pos_args) : m.call(*pos_args, **kw_args)
          result.to_s
        ensure
          Thread.current[:view_broadcast_rendering] = prev_rendering
          Thread.current[:view_broadcast_request_controller] = prev_req_controller
          if defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller=)
            ActionController::Current.controller = prev_controller
          end
        end
      end

      def _cruby_record_action(action, streamables, target:, targets:, html:, content:, attributes:, partial: nil, template: nil, locals: nil, formats: nil)
        stream = _cruby_stream_name(streamables)
        return nil if stream.nil?
        body = _cruby_render_broadcast_body(
          html: html,
          content: content,
          partial: partial,
          template: template,
          locals: locals,
          formats: formats
        )
        attr_str = _rh_turbo_attributes_html(attributes)
        if target.nil? && !targets.nil?
          raw_targets = _rh_turbo_target(targets, selector: true)
          extra = %( targets="#{ActionView::ViewHelpers.html_escape(raw_targets)}")
          Broadcasts.record(action: action, stream: stream, target: "", html: body, attributes: "#{attr_str}#{extra}")
        else
          raw_target = _rh_turbo_target(target, selector: false)
          escaped_target = ActionView::ViewHelpers.html_escape(raw_target)
          Broadcasts.record(action: action, stream: stream, target: escaped_target, html: body, attributes: attr_str)
        end
      end

      def broadcast_replace_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        if REPLACE_EXPECTED[0] >= 0
          REPLACE_CALLS[0] = REPLACE_CALLS[0] + 1
          return nil
        end
        _cruby_record_action(:replace, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_replace_later_to(*streamables, **rendering)
        broadcast_replace_to(*streamables, **rendering)
      end

      def broadcast_update_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(:update, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_update_later_to(*streamables, **rendering)
        broadcast_update_to(*streamables, **rendering)
      end

      def broadcast_append_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(:append, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_append_later_to(*streamables, **rendering)
        broadcast_append_to(*streamables, **rendering)
      end

      def broadcast_prepend_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(:prepend, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_prepend_later_to(*streamables, **rendering)
        broadcast_prepend_to(*streamables, **rendering)
      end

      def broadcast_remove_to(*streamables, target: nil, targets: nil, attributes: "", **_rendering)
        if REMOVE_EXPECTED[0] >= 0
          REMOVE_CALLS[0] = REMOVE_CALLS[0] + 1
          return nil
        end
        stream = _cruby_stream_name(streamables)
        return nil if stream.nil?
        attr_str = _rh_turbo_attributes_html(attributes)
        if target.nil? && !targets.nil?
          raw_targets = _rh_turbo_target(targets, selector: true)
          extra = %( targets="#{ActionView::ViewHelpers.html_escape(raw_targets)}")
          Broadcasts.record(action: :remove, stream: stream, target: "", html: "", attributes: "#{attr_str}#{extra}")
        else
          raw_target = _rh_turbo_target(target, selector: false)
          escaped_target = ActionView::ViewHelpers.html_escape(raw_target)
          Broadcasts.record(action: :remove, stream: stream, target: escaped_target, html: "", attributes: attr_str)
        end
      end

      def broadcast_before_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(:before, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_after_to(*streamables, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(:after, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_action_to(*streamables, action:, target: nil, targets: nil, html: nil, content: nil, attributes: "", partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        _cruby_record_action(action.to_sym, streamables, target: target, targets: targets, html: html, content: content, attributes: attributes, partial: partial, template: template, locals: locals, formats: formats)
      end

      def broadcast_action_later_to(*streamables, action:, **rendering)
        if defined?(ActiveJob) && ActiveJob.enqueue_only
          ActiveJob.record_performed("Turbo::Streams::BroadcastStreamJob")
          ActiveJob.hold_at("Turbo::Streams::BroadcastStreamJob", 0.0, -> {
            broadcast_action_to(*streamables, action: action, **rendering)
          })
          nil
        else
          broadcast_action_to(*streamables, action: action, **rendering)
        end
      end

      def broadcast_render_to(*streamables, html: nil, content: nil, partial: nil, template: nil, locals: nil, formats: nil, **_rendering)
        stream = _cruby_stream_name(streamables)
        return nil if stream.nil?
        body = _cruby_render_broadcast_body(
          html: html,
          content: content,
          partial: partial,
          template: template,
          locals: locals,
          formats: formats,
          default_format: "turbo_stream"
        )
        Broadcasts.log_append({ action: :message, stream: stream, payload: body })
        Broadcasts::TRANSPORTS[0].broadcast(stream, body)
        nil
      end

      def broadcast_render_later_to(*streamables, **rendering)
        if defined?(ActiveJob) && ActiveJob.enqueue_only
          ActiveJob.record_performed("Turbo::Streams::BroadcastStreamJob")
          ActiveJob.hold_at("Turbo::Streams::BroadcastStreamJob", 0.0, -> {
            broadcast_render_to(*streamables, **rendering)
          })
          nil
        else
          broadcast_render_to(*streamables, **rendering)
        end
      end
    end
  end
end
