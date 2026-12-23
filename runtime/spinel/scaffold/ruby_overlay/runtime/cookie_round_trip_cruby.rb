# frozen_string_literal: true
require "erb"
# A request's cookie round trip, once per distinct input, on CRuby/JRuby.
#
# A browser resends the same Cookie header on every request, and
# CgiIo.parse_cookies splits, strips and url-decodes it each time. The
# last header parsed is kept with its answer in `Thread.current[]`, which
# is local to the fiber: one memo per thread where a request runs on its
# thread's own fiber, one per fiber where a server runs requests in
# fibers (a new fiber starts with none and parses as the shared code
# does). A request that carries the kept header gets a new Hash of new
# Strings with the same contents (encodings included), so no caller ever
# holds what another request holds, and a caller that mutates its Hash or
# a value changes nothing for the next one.
#
# A permanent cookie's Expires (CookieJar.permanent_expires) is
# `20.years.from_now` at second resolution: every write within one second
# formats the same date. It is formatted once per second of `Time.now` (the
# clock the shared method reads, which `travel_to` stubs), and a text whose
# computation straddled a tick is not kept.
module CgiIoCookieMemo
  def parse_cookies(header)
    return super unless header.is_a?(String) && !header.empty?
    memo = Thread.current[:rh_cookie_memo]
    return memo[1].transform_values(&:dup) if !memo.nil? && memo[0] == header
    parsed = super
    key = header.frozen? ? header : header.dup.freeze
    Thread.current[:rh_cookie_memo] = [key, parsed.transform_values(&:dup).freeze].freeze
    parsed
  end
end
CgiIo.singleton_class.prepend(CgiIoCookieMemo) if defined?(CgiIo)

module CookieJarPermanentExpiresMemo
  def permanent_expires
    second = Time.now.to_i
    memo = @rh_permanent_expires
    return memo[1].dup if !memo.nil? && memo[0] == second
    text = super
    @rh_permanent_expires = [second, text.dup.freeze].freeze if Time.now.to_i == second
    text
  end
end
ActionController::CookieJar.singleton_class.prepend(CookieJarPermanentExpiresMemo) if defined?(ActionController::CookieJar)

# Re-tag valid UTF-8 bytes that arrived as ASCII-8BIT (for instance TEXT columns
# stored via SQLite `X'...'` hex literals to preserve embedded NUL bytes) before
# JSON-escaping so `Array#join` in `ActionController::JsonRender.emit_json`
# never raises `Encoding::CompatibilityError` against UTF-8 sibling fields.
module JsonRenderUtf8Overlay
  def quote_json(s)
    if s.is_a?(String) && s.encoding == Encoding::BINARY
      utf8 = s.dup.force_encoding(Encoding::UTF_8)
      s = utf8 if utf8.valid_encoding?
    end
    super(s)
  end
end
ActionController::JsonRender.singleton_class.prepend(JsonRenderUtf8Overlay) if defined?(ActionController::JsonRender)

# Rails' CookieJar#[]= / PermanentCookieJar#[]= accept an options Hash
# (`{ value: "1", same_site: :lax, httponly: true, secure: true, expires: t }`)
# in addition to plain values. Unwrap Hash writes on CRuby so cookie flags and
# raw string values match Rails without adding Hash-union typing to strict targets.
if defined?(ActionController::CookieJar)
  module ActionController
    class CookieJar
      def []=(key, value)
        if value.is_a?(Hash)
          raw_val = value.key?(:value) ? value[:value] : value["value"]
          stored = raw_set(key, raw_val)
          httponly = if value.key?(:httponly)
            value[:httponly]
          elsif value.key?("httponly")
            value["httponly"]
          else
            true
          end
          same_site = value.key?(:same_site) ? value[:same_site] : value["same_site"]
          secure = value.key?(:secure) ? value[:secure] : value["secure"]
          record_flags(key, !!httponly, same_site, !!secure)
          expires = value.key?(:expires) ? value[:expires] : value["expires"]
          record_expires(key, expires) if expires.respond_to?(:utc)
          stored
        else
          raw_set(key, value)
        end
      end
    end

    class PermanentCookieJar
      def []=(key, value)
        stored = (@jar[key] = value)
        @jar.record_permanent(key)
        stored
      end
    end

    class Base
      class InlineSafeBuffer < String
        def concat_raw(value)
          concat(value.to_s) unless value.nil?
        end
        alias_method :concat_raw_expr=, :concat_raw

        def concat_escaped(value)
          return if value.nil?
          if value.respond_to?(:html_safe?) && value.html_safe?
            concat(value.to_s)
          else
            concat(ActionView::ViewHelpers.html_escape(value.to_s))
          end
        end
        alias_method :concat_escaped_expr=, :concat_escaped
      end

      class AutoescapingErbCompiler < ::ERB::Compiler
        # Use setter assignment (matching Rails' Erubi `@output_buffer.append=`)
        # so block-opening ERB expressions (`<%= render layout: ... do %>`)
        # compile to valid Ruby syntax.
        def add_insert_cmd(out, content)
          if content.start_with?("=")
            out.push("@_erbout.concat_raw_expr = #{content[1..]}")
          else
            out.push("@_erbout.concat_escaped_expr = #{content}")
          end
        end
      end

      def self._render_html_value(value)
        return value.to_s if value.respond_to?(:html_safe?) && value.html_safe?
        ActionView::ViewHelpers.html_escape(value.to_s)
      end

      # Rails' `ApplicationController.render(inline: ..., locals: ..., assigns: ...)`
      # for out-of-request template / fragment rendering, matching Rails HTML
      # autoescaping for `html:` and `inline:` ERB interpolations.
      def self.render(*args, inline: nil, plain: nil, html: nil, body: nil, locals: {}, assigns: {}, **_opts)
        return plain.to_s unless plain.nil?
        return _render_html_value(html) unless html.nil?
        return body.to_s unless body.nil?
        source = inline
        if source.nil? && args.first.is_a?(Hash)
          h = args.first
          return h[:plain].to_s if h.key?(:plain)
          return _render_html_value(h[:html]) if h.key?(:html)
          return h[:body].to_s if h.key?(:body)
          source = h[:inline]
          locals = h[:locals] || locals
          assigns = h[:assigns] || assigns
        end
        return "" if source.nil?
        ctx = Class.new do
          include ActionView::Helpers::TagHelper if defined?(ActionView::Helpers::TagHelper)
          include ActionView::Helpers::FormOptionsHelper if defined?(ActionView::Helpers::FormOptionsHelper)

          def capture(*a, &blk)
            return "" unless blk
            prev = @_erbout
            buf = ::ActionController::Base::InlineSafeBuffer.new
            @_erbout = buf
            begin
              val = blk.call(*a)
              out = if buf.empty? && val.is_a?(String)
                val.respond_to?(:html_safe?) && val.html_safe? ? val : ActionView::ViewHelpers.html_escape(val)
              else
                buf.to_s
              end
            ensure
              @_erbout = prev
            end
            ActionView::ViewHelpers.raw(out)
          end

          def content_tag(name, content_or_options = nil, options = nil, &blk)
            if blk
              opts = content_or_options.is_a?(Hash) ? content_or_options : (options || {})
              ActionView::ViewHelpers.raw(ActionView::ViewHelpers.content_tag_html(name, capture(&blk).to_s, opts))
            else
              ActionView::ViewHelpers.raw(ActionView::ViewHelpers.content_tag(name, content_or_options, options || {}))
            end
          end

          def render(target = nil, partial: nil, layout: nil, locals: {}, **kw, &blk)
            view_name = (layout || partial || (target.is_a?(String) ? target : nil)).to_s
            raise ArgumentError, "render requires a partial or layout name" if view_name.empty?
            parts = view_name.split("/")
            stem = parts.pop.sub(/\A_/, "")
            mod = ::Views
            parts.each do |seg|
              const_name = seg.split("_").map(&:capitalize).join
              mod = mod.const_get(const_name, false)
            end
            meth = mod.method(stem)
            merged_locals = {}
            locals.each { |k, v| merged_locals[k.to_sym] = v } if locals.is_a?(Hash)
            kw.each { |k, v| merged_locals[k.to_sym] = v }
            captured = blk ? capture(&blk) : nil
            pos_args = []
            kw_args = {}
            first_pos = meth.parameters.find { |k, _| k == :req || k == :opt }&.last
            meth.parameters.each do |kind, pname|
              is_yield = !captured.nil? && !merged_locals.key?(pname) && (pname == :yield_body || pname == first_pos)
              case kind
              when :req
                pos_args << (is_yield ? captured : merged_locals[pname])
              when :opt
                if merged_locals.key?(pname)
                  pos_args << merged_locals[pname]
                elsif is_yield
                  pos_args << captured
                else
                  pos_args << nil
                end
              when :keyreq
                kw_args[pname] = (is_yield ? captured : merged_locals[pname])
              when :key
                if merged_locals.key?(pname)
                  kw_args[pname] = merged_locals[pname]
                elsif is_yield
                  kw_args[pname] = captured
                end
              end
            end
            rendered = kw_args.empty? ? meth.call(*pos_args) : meth.call(*pos_args, **kw_args)
            ActionView::ViewHelpers.raw(rendered.to_s)
          end

          def method_missing(name, *a, **kw, &blk)
            if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(name)
              return kw.empty? ? ActionView::ViewHelpers.public_send(name, *a, &blk) : ActionView::ViewHelpers.public_send(name, *a, **kw, &blk)
            end
            if defined?(RouteHelpers) && RouteHelpers.respond_to?(name)
              return kw.empty? ? RouteHelpers.public_send(name, *a, &blk) : RouteHelpers.public_send(name, *a, **kw, &blk)
            end
            super
          end

          def respond_to_missing?(name, include_private = false)
            (defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(name)) ||
              (defined?(RouteHelpers) && RouteHelpers.respond_to?(name)) ||
              super
          end
        end.new
        assigns.each { |k, v| ctx.instance_variable_set(:"@#{k}", v) } if assigns.is_a?(Hash)
        b = ctx.instance_eval("binding")
        if locals.is_a?(Hash)
          locals.each { |k, v| b.local_variable_set(k.to_sym, v) }
        end
        compiler = AutoescapingErbCompiler.new("-")
        compiler.put_cmd = "@_erbout.concat_raw"
        compiler.pre_cmd = ["@_erbout = ::ActionController::Base::InlineSafeBuffer.new"]
        compiler.post_cmd = ["@_erbout"]
        compiled, = compiler.compile(source.to_s)
        eval(compiled, b).to_s # rubocop:disable Security/Eval -- ERB template execution
      end
    end
  end
end

# Rails / turbo-rails `Turbo.with_request_id` and `request-id` attribute on
# refresh broadcasts, plus `broadcast.action_cable` instrumentation on CRuby.
module Turbo
  def self.current_request_id
    Thread.current[:__rh_turbo_request_id]
  end

  def self.current_request_id=(request_id)
    Thread.current[:__rh_turbo_request_id] = request_id
  end

  def self.with_request_id(request_id)
    previous = current_request_id
    self.current_request_id = request_id
    yield
  ensure
    self.current_request_id = previous
  end

  if defined?(Turbo::StreamsChannel)
    class StreamsChannel
      def self.broadcast_refresh_to(*streamables, **attributes)
        parts = streamables.flatten.reject do |streamable|
          streamable.nil? || streamable == false || (streamable.is_a?(String) && streamable.strip.empty?)
        end
        return nil if parts.empty?
        attrs = attributes.dup
        rid = attrs.delete(:request_id) || attrs.delete("request_id") || Turbo.current_request_id
        attr_str = +""
        attr_str << " request-id=\"#{ActionView::ViewHelpers.html_escape(rid.to_s)}\"" if rid && !rid.to_s.empty?
        attrs.each do |k, v|
          next if v.nil?
          attr_name = k.to_s.tr("_", "-")
          next if attr_name.downcase == "action"
          attr_str << ActionView::ViewHelpers.tag_attr(attr_name, v)
        end
        Broadcasts.record(
          action: :refresh,
          stream: Turbo::Streams::StreamName.stream_name_from(parts),
          target: "",
          html: "",
          attributes: attr_str
        )
      end
    end
  end
end

if defined?(Broadcasts)
  module RhBroadcastActionCableInstrumentation
    def record(action:, stream:, target:, html:, attributes: "")
      fragment = render_fragment(action: action, target: target, html: html, attributes: attributes)
      if defined?(ActiveSupport::Notifications)
        ActiveSupport::Notifications.instrument("broadcast.action_cable", broadcasting: stream, message: fragment) do
          super
        end
      else
        super
      end
    end
  end
  Broadcasts.singleton_class.prepend(RhBroadcastActionCableInstrumentation)
end

if defined?(ActionCable::Server)
  module RhActionCableServerBroadcastInstrumentation
    def broadcast(stream, payload, coder: :json)
      if defined?(ActiveSupport::Notifications)
        ActiveSupport::Notifications.instrument("broadcast.action_cable", broadcasting: stream, message: payload) do
          super
        end
      else
        super
      end
    end
  end
  ActionCable::Server.prepend(RhActionCableServerBroadcastInstrumentation)
end

# Loaded after `runtime/active_support_ext`: accept any Enumerable /
# ActiveRecord::Result (not only indexable Arrays) in `ActiveSupport.sole`.
module ActiveSupport
  def self.sole(list)
    if list.respond_to?(:length) && list.respond_to?(:[])
      n = list.length
      raise "no item found" if n == 0
      raise "multiple items found" if n > 1
      return list[0]
    end
    arr = list.to_a
    raise "no item found" if arr.empty?
    raise "multiple items found" if arr.length > 1
    arr[0]
  end
end

# Rails' `ActionDispatch::Cookies::CookieJar#[]` returns `nil` when a cookie
# is absent or deleted, while keeping internal `raw(key)` returning `""` for
# the shared signed/encrypted jar paths.
module CookieJarNilAbsent
  def [](key)
    k = key.to_s
    return nil if @deleted.key?(k)
    return @out[k] if @out.key?(k)
    return @inbound[k] if @inbound.key?(k)
    nil
  end
end
ActionController::CookieJar.prepend(CookieJarNilAbsent) if defined?(ActionController::CookieJar)
