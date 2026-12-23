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

# Rails' `GlobalID.app` and `GlobalID::Locator.use(app, locator)` with
# `BaseLocator` / `UnscopedLocator` so custom app locators intercept
# `GlobalID::Locator.locate` and `locate_signed` (e.g. request-scoped caches).
module GlobalID
  def self.app
    if instance_variable_defined?(:@app) && !@app.nil?
      @app
    elsif defined?(Rails) && Rails.respond_to?(:application) && Rails.application.respond_to?(:global_id_app)
      Rails.application.global_id_app
    else
      "app"
    end
  end unless respond_to?(:app)

  def self.app=(name)
    @app = name.to_s
  end unless respond_to?(:app=)

  class ResolvedGID
    attr_reader :app, :model_name, :model_id, :uri

    def initialize(app:, model_name:, model_id:)
      @app = app.to_s
      @model_name = model_name.to_s
      @model_id = model_id.to_s
      @uri = "gid://#{@app}/#{@model_name}/#{@model_id}"
    end

    def to_s
      @uri
    end

    def model_class
      Object.const_get(@model_name)
    end

    def find(options = {})
      klass = model_class
      id = @model_id.match?(/\A-?\d+\z/) ? @model_id.to_i : @model_id
      klass.find(id)
    end
  end

  module Locator
    def self._rh_resolve_model_class(model_name)
      klass = Object.const_get(model_name)
      klass.respond_to?(:find) ? klass : nil
    rescue NameError
      nil
    end
    class BaseLocator
      def locate(gid, options = {})
        gid.find(options)
      end

      def locate_many(gids, options = {})
        gids.map { |gid| locate(gid, options) }
      end
    end

    class UnscopedLocator < BaseLocator
      def locate(gid, options = {})
        klass = gid.model_class
        id = gid.model_id.match?(/\A-?\d+\z/) ? gid.model_id.to_i : gid.model_id
        if klass.respond_to?(:unscoped)
          klass.unscoped { klass.find(id) }
        else
          klass.find(id)
        end
      end
    end

    module CustomLocatorDispatch
      # Not a registry of its own: `ActionText::Attachable.locate` and `locators.delete` use `active_record_bang.rb`'s.
      def _rh_custom_locator_for(app_name)
        find_locator(app_name)
      end

      def _rh_dispatch_custom_locator(app_name, model_name, model_id, options = {})
        locator = _rh_custom_locator_for(app_name)
        return :__rh_no_custom_locator if locator.nil?
        gid = GlobalID::ResolvedGID.new(app: app_name, model_name: model_name, model_id: model_id)
        if locator.respond_to?(:locate)
          locator.locate(gid, options)
        elsif locator.respond_to?(:call)
          locator.call(gid)
        else
          :__rh_no_custom_locator
        end
      end

      def locate(gid_param, only: nil, **options)
        uri_str = if gid_param.respond_to?(:uri)
          gid_param.uri.to_s
        elsif gid_param.respond_to?(:to_s) && gid_param.to_s.start_with?("gid://")
          gid_param.to_s
        end
        if uri_str
          parts = uri_str.delete_prefix("gid://").split("/", 3)
          if parts.length == 3
            app_name, model_name, model_id = parts
            if only.nil? || Array(only).any? { |c| c.name == model_name }
              res = _rh_dispatch_custom_locator(app_name, model_name, model_id, options)
              return res unless res.equal?(:__rh_no_custom_locator)
              if only.nil?
                klass = GlobalID::Locator._rh_resolve_model_class(model_name)
                return klass ? klass.find(model_id.match?(/\A-?\d+\z/) ? model_id.to_i : model_id) : nil
              end
            end
          end
        end
        if only.nil?
          parts = respond_to?(:parts_from) ? parts_from(gid_param) : nil
          if parts && parts.length >= 3
            res = _rh_dispatch_custom_locator(parts[0], parts[1], parts[2], options)
            return res unless res.equal?(:__rh_no_custom_locator)
            klass = GlobalID::Locator._rh_resolve_model_class(parts[1])
            return klass ? klass.find(parts[2].match?(/\A-?\d+\z/) ? parts[2].to_i : parts[2]) : nil
          end
          return nil
        end
        parts = respond_to?(:parts_from) ? parts_from(gid_param) : nil
        if parts && parts.length >= 3 && Array(only).any? { |c| c.name == parts[1] }
          res = _rh_dispatch_custom_locator(parts[0], parts[1], parts[2], options)
          return res unless res.equal?(:__rh_no_custom_locator)
        end
        super(gid_param, only: only)
      end

      def locate_signed(sgid, only: nil, **opts)
        purpose = opts[:for]
        parts = respond_to?(:parts_from_signed) ? parts_from_signed(sgid, purpose) : nil
        if parts && parts.length >= 3
          if only.nil? || Array(only).any? { |c| c.name == parts[1] }
            res = _rh_dispatch_custom_locator(parts[0], parts[1], parts[2], opts)
            return res unless res.equal?(:__rh_no_custom_locator)
            if only.nil?
              klass = GlobalID::Locator._rh_resolve_model_class(parts[1])
              return klass ? klass.find(parts[2].match?(/\A-?\d+\z/) ? parts[2].to_i : parts[2]) : nil
            end
          end
        end
        return nil if only.nil?
        super(sgid, only: only, **opts)
      end
    end

    singleton_class.prepend(CustomLocatorDispatch)
  end
end
