# frozen_string_literal: true
# CRuby-only runtime parity extensions loaded after `action_controller_render`,
# `turbo_streams`, `global_id_locator`, and `active_record/connection`, and
# before `app/models`:
# - `ActionController::Base#render(body:)` keyword argument and non-textual
#   `Content-Type` preservation (no `; charset=utf-8` on binary MIME types).
# - `Turbo::StreamsChannel.broadcast_render_to` / `broadcast_render_later_to`
#   rendering emitted `Views::*` `_turbo_stream` partials and honoring
#   `suppressing_turbo_broadcasts`.
# - `GlobalID::Locator::BaseLocator`, `UnscopedLocator`, `GlobalID.app`, and
#   `GlobalID::Locator.use(app, locator)` custom locator dispatch.
require "cgi"
require "json"

module ActionController
  module RenderBodyKwargCruby
    RENDER_BODY_UNSET = Object.new.freeze

    TEXTUAL_CONTENT_TYPE_RE = /\A(?:text\/|application\/(?:json|javascript|ecmascript|xml|x-www-form-urlencoded)\b|[^;\s]+\+(?:json|xml)\b)/i

    def render(pos_body = RENDER_BODY_UNSET, body: RENDER_BODY_UNSET, status: :ok, content_type: nil, location: nil, **extra)
      if pos_body.equal?(RENDER_BODY_UNSET) && body.equal?(RENDER_BODY_UNSET)
        return super(status: status, content_type: content_type, location: location, **extra)
      end
      # As `TurboStreamRenderCruby#render`, for an app without it.
      raise ArgumentError, "locals: inside a forwarded Hash does not reach the template; write it at the render" unless extra[:locals].nil? || extra[:locals].empty?

      resolved_body = if !pos_body.equal?(RENDER_BODY_UNSET)
        pos_body
      else
        body.nil? ? "" : body.to_s
      end

      raw_ct = content_type.nil? ? nil : head_option_content_type(content_type).to_s
      non_textual_ct = raw_ct && !raw_ct.empty? &&
                       !raw_ct.match?(/;\s*charset=/i) &&
                       !raw_ct.match?(TEXTUAL_CONTENT_TYPE_RE)

      if non_textual_ct
        res = super(resolved_body, status: status, content_type: nil, location: location)
        @_content_type = raw_ct
        res
      else
        super(resolved_body, status: status, content_type: content_type, location: location)
      end
    end

    # CRuby `ActionController::Base#render_unsupported_browser`: render
    # `public/406-unsupported-browser.html` with status 406 and emit
    # `render_template.action_view` like Rails' ActionPack default
    # `allow_browser` block (for both HTML and JSON requests).
    def render_unsupported_browser
      raise AbstractController::DoubleRenderError if @_performed
      started = ActiveSupport::Notifications.render_start
      path = if defined?(Rails) && Rails.respond_to?(:root) && Rails.root
        Rails.root.join("public/406-unsupported-browser.html").to_s
      else
        "public/406-unsupported-browser.html"
      end
      @_status = 406
      @_body = File.file?(path) ? File.read(path) : ""
      @_content_type = "text/html; charset=utf-8"
      @_performed = true
      ActiveSupport::Notifications.render_finish("render_template.action_view".freeze, path, started)
      nil
    end
  end

  Base.prepend(RenderBodyKwargCruby) if defined?(Base)
end

# Rails/turbo-rails' `Turbo::StreamsChannel` CRuby parity:
# - Render `.turbo_stream.erb` partials in `broadcast_render_to` and
#   `broadcast_render_later_to`, recording each emitted `<turbo-stream>` action.
# - Honor `Thread.current[:__rh_suppressing_turbo_broadcasts]` when models run
#   inside `suppressing_turbo_broadcasts { ... }`.
# Defined directly on `StreamsChannel.singleton_class` via `alias_method` rather
# than `prepend` so Minitest's `Turbo::StreamsChannel.stub(:broadcast_*, ...)`
# replaces the method cleanly without recursing through a prepended wrapper.
if defined?(Turbo::StreamsChannel)
  class << Turbo::StreamsChannel
    %i[
      broadcast_replace_to
      broadcast_update_to
      broadcast_remove_to
      broadcast_append_to
      broadcast_prepend_to
      broadcast_refresh_to
      broadcast_refresh_later_to
    ].each do |meth_name|
      orig_name = :"__rh_orig_#{meth_name}"
      next unless method_defined?(meth_name) && !method_defined?(orig_name)
      alias_method orig_name, meth_name
      define_method(meth_name) do |*args, **kwargs|
        return nil if Thread.current[:__rh_suppressing_turbo_broadcasts]
        send(orig_name, *args, **kwargs)
      end
    end

    unless method_defined?(:__rh_orig_broadcast_render_to)
      alias_method :__rh_orig_broadcast_render_to, :broadcast_render_to if method_defined?(:broadcast_render_to)
    end

    def broadcast_render_to(*streamables, partial: nil, locals: {}, **opts)
        return nil if Thread.current[:__rh_suppressing_turbo_broadcasts]
        parts = streamables.flatten.reject do |streamable|
          streamable.nil? || streamable == false || (streamable.is_a?(String) && streamable.strip.empty?)
        end
        return nil if parts.empty?
        stream_name = if defined?(Turbo::Streams::StreamName) && Turbo::Streams::StreamName.respond_to?(:stream_name_from)
          Turbo::Streams::StreamName.stream_name_from(parts)
        else
          parts.map(&:to_s).join(":")
        end
        prev_rendering = Thread.current[:view_broadcast_rendering]
        prev_controller = defined?(ActionController::Current) ? ActionController::Current.controller : nil
        prev_req_controller = Thread.current[:view_broadcast_request_controller]
        html = begin
          if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:begin_broadcast_render)
            ActionView::ViewHelpers.begin_broadcast_render
          else
            Thread.current[:view_broadcast_rendering] = true
          end
          _rh_render_turbo_stream_partial(partial, locals || {})
        ensure
          Thread.current[:view_broadcast_rendering] = prev_rendering
          Thread.current[:view_broadcast_request_controller] = prev_req_controller
          if defined?(ActionController::Current) && ActionController::Current.respond_to?(:controller=)
            ActionController::Current.controller = prev_controller
          end
        end
        return __rh_orig_broadcast_render_to(*streamables, partial: partial, locals: locals, **opts) if html.nil? && respond_to?(:__rh_orig_broadcast_render_to, true)
        return nil if html.nil?

        matched = false
        html.to_s.scan(/<turbo-stream\b([^>]*)>(.*?)<\/turbo-stream>/m) do |attr_str, inner|
          matched = true
          action_m = attr_str.match(/(?:^|\s)action=(?:"([^"]*)"|'([^']*)')/)
          action = (action_m && (action_m[1] || action_m[2]))
          action = "replace" if action.nil? || action.empty?
          target_m = attr_str.match(/(?:^|\s)target=(?:"([^"]*)"|'([^']*)')/)
          target = (target_m && (target_m[1] || target_m[2])) || ""
          body = inner[/\A\s*<template>(.*)<\/template>\s*\z/m, 1] || inner
          extra = attr_str.gsub(/(?:^|\s)(?:action|target)=(?:"[^"]*"|'[^']*')/, "").strip
          Broadcasts.record(
            action: action.to_sym,
            stream: stream_name,
            target: target,
            html: body,
            attributes: extra.empty? ? "" : " #{extra}"
          )
        end
        unless matched
          Broadcasts.record(action: :render, stream: stream_name, target: "", html: html.to_s)
        end
        nil
      end

      def broadcast_render_later_to(*streamables, partial: nil, locals: {}, **opts)
        return nil if Thread.current[:__rh_suppressing_turbo_broadcasts]
        broadcast_render_to(*streamables, partial: partial, locals: locals, **opts)
      end

      private

      def _rh_render_turbo_stream_partial(partial, locals)
        return nil if partial.nil? || partial.to_s.empty?
        segments = partial.to_s.sub(%r{\A/+}, "").split("/")
        return nil if segments.any? { |s| s.empty? || s == "." || s == ".." }
        base = segments.pop
        return nil if base.nil? || base.empty? || base.include?("/") || base.include?("\\")

        dir = segments.join("/")
        root = defined?(Rails) && Rails.respond_to?(:root) ? Rails.root.to_s : Dir.pwd
        ["app/views/#{dir}/_#{base}_turbo_stream.rb", "app/views/#{dir}/_#{base}.rb"].each do |rel|
          full = File.join(root, rel)
          if File.file?(full)
            require full
            break
          end
        end

        return nil unless defined?(::Views)
        mod = ::Views
        segments.each do |seg|
          const_name = ActiveSupport::Inflector.camelize(seg)
          return nil unless mod.const_defined?(const_name, false)
          mod = mod.const_get(const_name, false)
        end

        method_name = :"#{base}_turbo_stream"
        method_name = base.to_sym unless mod.respond_to?(method_name)
        return nil unless mod.respond_to?(method_name)

        loc_map = {}
        locals.each { |k, v| loc_map[k.to_sym] = v }
        meth = mod.method(method_name)
        pos_args = []
        pending_opt_nils = 0
        kw_args = {}
        meth.parameters.each do |kind, pname|
          case kind
          when :req
            pending_opt_nils.times { pos_args << nil }
            pending_opt_nils = 0
            pos_args << loc_map[pname]
          when :opt
            if loc_map.key?(pname)
              pending_opt_nils.times { pos_args << nil }
              pending_opt_nils = 0
              pos_args << loc_map[pname]
            else
              pending_opt_nils += 1
            end
          when :keyreq, :key
            kw_args[pname] = loc_map[pname] if loc_map.key?(pname)
          end
        end
        if kw_args.empty?
          meth.call(*pos_args)
        else
          meth.call(*pos_args, **kw_args)
        end
      end
  end
end

if defined?(ActiveRecord::Base) && !ActiveRecord::Base.respond_to?(:suppressing_turbo_broadcasts)
  module ActiveRecord
    class Base
      def self.suppressing_turbo_broadcasts
        prev = Thread.current[:__rh_suppressing_turbo_broadcasts]
        Thread.current[:__rh_suppressing_turbo_broadcasts] = true
        yield
      ensure
        Thread.current[:__rh_suppressing_turbo_broadcasts] = prev
      end

      def self.suppressed_turbo_broadcasts?
        Thread.current[:__rh_suppressing_turbo_broadcasts] == true
      end
    end
  end
end
