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

if defined?(ActionController::CookieJar)
  module ActionController
    class CookieJar
      def escape_cookie_value(value)
        CGI.escape(value)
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

      def form_authenticity_token(form_options: nil)
        if form_options.is_a?(Hash) && form_options[:action]
          ActionController::AuthenticityToken.masked_for(
            form_options[:action].to_s,
            (form_options[:method] || "post").to_s
          )
        else
          ActionController::AuthenticityToken.masked
        end
      end

      # Rails' `ApplicationController.render(inline: ..., locals: ..., assigns: ...)`
      # and `FooController.render(:action, layout: ..., assigns: ..., locals: ...)`
      # for out-of-request template / fragment rendering, matching Rails HTML
      # autoescaping for `html:` and `inline:` ERB interpolations.
      def self.render(*args, inline: nil, plain: nil, html: nil, body: nil, template: nil, action: nil, partial: nil, layout: nil, locals: {}, assigns: {}, **opts)
        return plain.to_s unless plain.nil?
        return _render_html_value(html) unless html.nil?
        return body.to_s unless body.nil?
        source = inline
        target = template || action || partial
        is_partial = !partial.nil?
        if source.nil? && target.nil? && args.first.is_a?(Hash)
          h = args.first
          return h[:plain].to_s if h.key?(:plain)
          return _render_html_value(h[:html]) if h.key?(:html)
          return h[:body].to_s if h.key?(:body)
          source = h[:inline]
          target = h[:template] || h[:action] || h[:partial]
          is_partial = h.key?(:partial) && !h[:partial].nil?
          layout = h[:layout] if h.key?(:layout)
          locals = h[:locals] || locals
          assigns = h[:assigns] || assigns
        elsif source.nil? && target.nil? && (args.first.is_a?(Symbol) || args.first.is_a?(String))
          target = args.first.to_s
        elsif source.nil? && target.nil? && args.first.respond_to?(:to_partial_path)
          record = args.first
          target = record.to_partial_path
          is_partial = true
          locals = { target.split("/").last.to_sym => record }.merge(locals)
        end
        if source.nil? && !target.nil? && defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:render_view_dynamic)
          view_path = target.to_s
          unless view_path.include?("/")
            ctrl_path = if respond_to?(:controller_path)
              controller_path.to_s
            else
              inst = allocate
              if inst.respond_to?(:controller_path)
                inst.controller_path.to_s
              else
                name.to_s.sub(/Controller\z/, "").split("::").map { |seg|
                  seg.gsub(/([A-Z]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase
                }.join("/")
              end
            end
            view_path = ctrl_path.empty? ? view_path : "#{ctrl_path}/#{view_path}"
          end
          ctrl = new
          req = ActionDispatch::Request.for(
            { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/", "HTTP_HOST" => "example.org", "QUERY_STRING" => "" },
            {}
          )
          ctrl.request = req if ctrl.respond_to?(:request=)
          ctrl.flash = ActionDispatch::Flash.new if ctrl.respond_to?(:flash=) && defined?(ActionDispatch::Flash)
          assigns.each { |k, v| ctrl.instance_variable_set(:"@#{k}", v) } if assigns.is_a?(Hash)
          prev_ctrl = ActionController::Current.controller if defined?(ActionController::Current)
          prev_req = ActionController::Current.request if defined?(ActionController::Current)
          begin
            if defined?(ActionController::Current)
              ActionController::Current.controller = ctrl
              ActionController::Current.request = req
            end
            merged_locals = {}
            assigns.each { |k, v| merged_locals[k.to_sym] = v } if assigns.is_a?(Hash)
            locals.each { |k, v| merged_locals[k.to_sym] = v } if locals.is_a?(Hash)
            render_opts = is_partial ? { partial: view_path, locals: merged_locals } : { template: view_path, locals: merged_locals }
            render_opts[:layout] = layout if layout
            return ActionView::ViewHelpers.render_view_dynamic(render_opts).to_s
          ensure
            if defined?(ActionController::Current)
              ActionController::Current.controller = prev_ctrl
              ActionController::Current.request = prev_req
            end
          end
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

      # Rails' `ActionController::Base.action(:show)`: returns a Rack endpoint
      # callable with `env`, as used by `config.exceptions_app`
      # (`ErrorPagesController.action(:show).call(env)`).
      def self.action(action_name)
        klass = self
        act = action_name.to_sym
        lambda do |env|
          rack_env = env.is_a?(Hash) ? env.dup : {}
          rack_env["REQUEST_METHOD"] ||= "GET"
          rack_env["PATH_INFO"] ||= "/"
          rack_env["QUERY_STRING"] ||= ""
          rack_env["HTTP_HOST"] ||= "www.example.com"
          ctrl = klass.new
          ctrl.params = {}
          ctrl.path_parameters = {}
          ctrl.session = rack_env["rack.session"].is_a?(ActionDispatch::Session) ? rack_env["rack.session"] : ActionDispatch::Session.new
          ctrl.flash = ActionDispatch::Flash.new
          ctrl.cookies = ActionController::CookieJar.new({})
          ctrl.request_method = rack_env["REQUEST_METHOD"].to_s
          ctrl.request_path = rack_env["PATH_INFO"].to_s
          accept = rack_env.fetch("HTTP_ACCEPT", "").to_s
          req_ct = rack_env.fetch("CONTENT_TYPE", "").to_s
          xhr = rack_env.fetch("HTTP_X_REQUESTED_WITH", "").to_s
          negotiated = if accept.empty? && xhr.empty? && req_ct.empty?
            "html"
          else
            ActionDispatch::MimeNegotiation.format_name("", accept, xhr, req_ct)
          end
          ctrl.request_format = case negotiated
                                when "json" then :json
                                when "turbo_stream" then :turbo_stream
                                when "xml" then :xml
                                when "rss" then :rss
                                else :html
                                end
          ctrl.accepts_any_format = !accept.include?(",") && accept.split(";", 2)[0].to_s.strip == "*/*"
          ctrl.accept_header = accept
          ctrl.accepted_format_names = ActionDispatch::MimeNegotiation.accepted_formats(accept)
          ctrl.explicit_format = ""
          ctrl.explicit_format_registered = true
          req = ActionDispatch::Request.for(rack_env, {})
          req.format = negotiated
          req.session = ctrl.session
          ctrl.request = req
          prev_ctrl = ActionController::Current.controller if defined?(ActionController::Current)
          prev_req = ActionController::Current.request if defined?(ActionController::Current)
          begin
            if defined?(ActionController::Current)
              ActionController::Current.controller = ctrl
              ActionController::Current.request = req
            end
            ActionView::ViewHelpers.reset_slots! if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:reset_slots!)
            invoke = lambda do
              if ctrl.method(:process_action).owner == ActionController::Base
                ctrl.assign_action_name(act) if ctrl.respond_to?(:assign_action_name)
                ctrl.public_send(act)
              else
                ctrl.process_action(act)
              end
            end
            if defined?(Db) && !Db.in_lease?
              Db.with_connection { invoke.call }
            else
              invoke.call
            end
          ensure
            if defined?(ActionController::Current)
              ActionController::Current.controller = prev_ctrl
              ActionController::Current.request = prev_req
            end
          end
          hdrs = { "Content-Type" => ctrl.content_type.to_s }
          if ctrl.respond_to?(:headers) && ctrl.headers.respond_to?(:size)
            hi = 0
            hn = ctrl.headers.size
            while hi < hn
              hdrs[ctrl.headers.key_at(hi).to_s] = ctrl.headers.val_at(hi)
              hi += 1
            end
          end
          hdrs["Location"] = ctrl.location if ctrl.location
          [ctrl.status.to_i, hdrs, [ctrl.__rh_response_body.to_s]]
        end
      end
    end

    module RhRedirectToInstrumentation
      def _rh_filter_redirect_location(location)
        return location unless location.is_a?(String) && location.include?("?")
        return location unless defined?(Rails) && Rails.respond_to?(:application) && defined?(ActiveSupport::ParameterFilter)
        filters = Rails.application.config_filter_parameters
        return location if filters.nil? || filters.empty?
        base_and_q, frag_sep, frag = location.partition("#")
        base, q_sep, query = base_and_q.partition("?")
        return location if query.empty?
        pf = ActiveSupport::ParameterFilter.new(filters)
        filtered_pairs = query.split("&", -1).map do |pair|
          next pair if pair.empty?
          k, eq, v = pair.partition("=")
          if eq.empty?
            pair
          else
            decoded_k = defined?(Rack::Utils) ? Rack::Utils.unescape(k) : k
            filtered = pf.filter(decoded_k => v)
            "#{k}=#{filtered[decoded_k]}"
          end
        end
        "#{base}#{q_sep}#{filtered_pairs.join("&")}#{frag_sep}#{frag}"
      end

      def redirect_to(*args, **kwargs)
        result = kwargs.empty? ? super(*args) : super(*args, **kwargs)
        if defined?(ActiveSupport::Notifications) && location
          payload = { status: status, location: _rh_filter_redirect_location(location) }
          ActiveSupport::Notifications.instrument("redirect_to.action_controller", payload) {}
        end
        result
      end
    end
    Base.prepend(RhRedirectToInstrumentation)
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
# ActiveRecord::Result (not only indexable Arrays) in `ActiveSupport.sole`,
# and delegate ActiveRecord relations / association proxies to `#sole` so
# `owner.items.sole` probes `LIMIT 2` without loading the association cache
# and raises `RecordNotFound` / `SoleRecordExceeded` just like Rails.
module ActiveSupport
  def self.sole(list)
    if (defined?(ActiveRecord::Relation) && list.is_a?(ActiveRecord::Relation)) ||
       (defined?(ActiveRecord::Associations::UnloadedCollectionProxy) && list.is_a?(ActiveRecord::Associations::UnloadedCollectionProxy)) ||
       (defined?(ActiveRecord::Associations::CollectionProxy) && list.is_a?(ActiveRecord::Associations::CollectionProxy))
      return list.sole
    end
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

# Validate raw QUERY_STRING on `Params.wrap` (matching Rails'
# `ActionDispatch::Request#query_parameters` -> `ActionController::BadRequest`):
# rejects broken `%`-escapes (`?page=%`), non-UTF-8 decoded bytes
# (`descri%E7%E3o=1`), and conflicting scalar/nested keys (`page=1&page[x]=2`).
if defined?(Params)
  module RhValidateQueryStringOnWrap
    def _rh_validate_query_string!(qs)
      return if qs.nil? || qs.empty?
      if qs.match?(/(?:%(?![0-9a-fA-F]{2}))/)
        raise ActionController::BadRequest.new("Invalid query parameters: invalid %-encoding")
      end
      qs.split("&").each do |pair|
        next if pair.empty?
        raw_k, raw_v = pair.split("=", 2)
        [raw_k, raw_v].each do |part|
          next if part.nil?
          decoded = part.tr("+", " ").gsub(/%([0-9a-fA-F]{2})/) { [$1.hex].pack("C") }
          decoded.force_encoding(Encoding::UTF_8)
          unless decoded.valid_encoding?
            raise ActionController::BadRequest.new("Invalid query parameters: invalid byte sequence in UTF-8")
          end
        end
      end
      # Which keys conflict is left to Rack: `a[]=1&a=2` does not.
      # Rails' query parser does not enforce Rack 3.2's default 4096-param / 4 MB
      # `QueryLimitError` cap, so if Rack hits its limit we still validate key
      # conflicts with a raised limit rather than falsely returning 400.
      if defined?(Rack::Utils) && Rack::Utils.respond_to?(:parse_nested_query)
        begin
          Rack::Utils.parse_nested_query(qs)
        rescue StandardError => e
          if defined?(Rack::QueryParser::QueryLimitError) && e.is_a?(Rack::QueryParser::QueryLimitError)
            begin
              parser = Rack::QueryParser.new(
                Rack::QueryParser::Params,
                32,
                bytesize_limit: qs.bytesize + 1,
                params_limit: qs.count("&;") + 2
              )
              parser.parse_nested_query(qs)
            rescue ArgumentError
              nil
            rescue StandardError => inner
              raise ActionController::BadRequest.new("Invalid query parameters: #{inner.message}")
            end
          else
            raise ActionController::BadRequest.new("Invalid query parameters: #{e.message}")
          end
        end
      end
      nil
    end

    def wrap(params, request, key, use_include, include, exclude)
      if request && request.respond_to?(:env) && request.env.is_a?(Hash)
        _rh_validate_query_string!(request.env["QUERY_STRING"])
      end
      super
    end
  end
  Params.singleton_class.prepend(RhValidateQueryStringOnWrap)
end

# Validate raw QUERY_STRING at the entry of `_roundhouse_process_action`
# (inside any `process_action` concern hook like `ReceivedCallLogging`, and
# BEFORE a controller's own `rescue_from StandardError`), matching Rails'
# `ActionController::Instrumentation#process_action` reading
# `request.filtered_parameters` before dispatching to the action.
module RhValidateQueryBeforeProcessAction
  def _roundhouse_process_action(action_name)
    if defined?(Params) && Params.respond_to?(:_rh_validate_query_string!) &&
       respond_to?(:request) && request && request.respond_to?(:env) && request.env.is_a?(Hash)
      Params._rh_validate_query_string!(request.env["QUERY_STRING"])
    end
    super
  end
end

[
  (defined?(ActionController::Base) ? ActionController::Base : nil),
  (defined?(ActionController::API) ? ActionController::API : nil)
].compact.uniq.each do |ac_base|
  next if defined?(ActionController::API) && ac_base == ActionController::API && defined?(ActionController::Base) && ActionController::API < ActionController::Base
  ac_base.singleton_class.class_eval do
    next if method_defined?(:_rh_query_val_orig_method_added)
    alias_method :_rh_query_val_orig_method_added, :method_added
    define_method(:method_added) do |name|
      _rh_query_val_orig_method_added(name)
      if name == :_roundhouse_process_action
        self_idx = ancestors.index(self)
        mod_idx = ancestors.index(RhValidateQueryBeforeProcessAction)
        prepend(RhValidateQueryBeforeProcessAction) if mod_idx.nil? || (self_idx && mod_idx > self_idx)
      end
    end
  end
end
