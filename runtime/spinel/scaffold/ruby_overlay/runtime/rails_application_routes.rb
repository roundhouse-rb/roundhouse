# frozen_string_literal: true
# CRuby-only Rails::Application#routes surface.
#
# Lobsters' config/application.rb composes absolute URLs via
# `Rails.application.routes.url_helpers.root_url(host:, protocol:)`
# (Story#short_id_url and friends). The shared runtime's Application is
# deliberately empty (NameError over silent stubs); this overlay adds
# the real thing for CRuby: url_helpers resolves against the emitted
# RouteHelpers, and root_url composes protocol://host + root_path.
# Overlay, not shared runtime — the kwarg signature is exactly the
# forwarding shape strict targets refuse (see the kwarg-forwarding gap).
#
# `#routes` returns `RouteSet`, which is Rails' name for this object
# (`ActionDispatch::Routing::RouteSet`). The name must not be
# `RouteTable`: a nested `RouteTable` hides the emitted top-level
# `RouteTable` that `recognize_path` reads.
require "uri"
require "openssl"
require_relative "active_support_ordered_options"

module ActionController
  # Raised by `recognize_path` for a verb that Rails does not accept.
  # It lives in this overlay and not in runtime/ruby/, so `check` still
  # reports app code that names it. The Rails superclass is
  # `ActionControllerError`, which the runtime does not define.
  class UnknownHttpMethod < StandardError
  end

  class UrlGenerationError < StandardError
    RESERVED_URL_OPTIONS = %w[
      anchor domain host only_path original_script_name params port protocol
      relative_url_root script_name subdomain tld_length trailing_slash
    ].freeze

    def self.unmatched_constraints_with(controller, action, names, entries, unmatched, extra)
      shown = extra.is_a?(Hash) ? extra.reject { |key, _| RESERVED_URL_OPTIONS.include?(key.to_s) } : {}
      unmatched_constraints(
        controller, action,
        names + shown.keys.map(&:to_s),
        entries + shown.map { |key, value| { key => value }.inspect[1..-2] },
        unmatched
      )
    end
  end
end

module Rails
  def self.application
    @application ||= Application.new
  end

  class Application
    MAIN_LOAD_MUTEX = Mutex.new

    def self.shared_credentials
      @shared_credentials ||= yield
    end

    def routes
      RouteSet
    end

    def eager_load!
      nil
    end

    def reload_routes!
      nil
    end

    def self.dynamic_config_x
      @dynamic_config_x ||= ActiveSupport::OrderedOptions.new
    end

    # Rails' `ActiveSupport::CachingKeyGenerator` over `secret_key_base`
    # (1000 iterations). Rails 8.1's `active_support.set_key_generator_hash_digest_class`
    # switches `ActiveSupport::KeyGenerator.hash_digest_class` from SHA1 to SHA256
    # inside `config.after_initialize` (AFTER `config/initializers/*.rb` run), so an
    # initializer that calls `Rails.application.key_generator` constructs and caches a
    # SHA1-backed generator for `secret_key_base`, while callers after boot get SHA256.
    # Cached at the class level because `Rails.application` allocates a fresh
    # `Application` wrapper on each call; secret is snapshotted (`dup.freeze`)
    # so in-place mutations (`Rails.secret_key_base.replace(...)`) invalidate.
    def key_generator
      Rails::Application.cached_key_generator(secret_key_base.to_s)
    end

    def self.with_initializer_key_generator_digest
      prev = @initializer_key_generator_digest
      @initializer_key_generator_digest = true
      yield
    ensure
      @initializer_key_generator_digest = prev
    end

    @key_generator_mutex = Mutex.new

    def self.cached_key_generator(secret)
      entry = @key_generator_entry
      return entry[1] if entry && entry[0] == secret

      @key_generator_mutex.synchronize do
        entry = @key_generator_entry
        return entry[1] if entry && entry[0] == secret

        snapshot = secret.dup.freeze
        digest = @initializer_key_generator_digest ? "SHA1" : "SHA256"
        generator = KeyGenerator.new(snapshot, digest: digest)
        @key_generator_entry = [snapshot, generator].freeze
        MESSAGE_VERIFIERS.clear if defined?(MESSAGE_VERIFIERS)
        generator
      end
    end

    # Returns the application's cached KeyGenerator when `secret` matches the
    # active secret_key_base (or an already-cached generator for `secret`), so
    # MessageVerifier, MessageEncryptor, ActiveStorage::Blob#signed_id, cookies,
    # GlobalID, and Turbo Streams share the exact PBKDF2 hash digest Rails 8.1
    # cached (SHA1 if primed during config/initializers, SHA256 after boot).
    def self.key_generator_for(secret)
      s = secret.to_s
      entry = @key_generator_entry
      return entry[1] if entry && entry[0] == s
      if defined?(Rails) && Rails.respond_to?(:application) && Rails.application.secret_key_base.to_s == s
        return cached_key_generator(s)
      end
      nil
    end

    def self.key_generator_digest_for(secret)
      kg = key_generator_for(secret)
      kg ? kg.digest : "SHA256"
    end

    class KeyGenerator
      attr_reader :digest

      def initialize(secret, iterations: 1000, digest: "SHA256")
        @secret = secret
        @iterations = iterations
        @digest = digest
        @cache = {}
      end

      def generate_key(salt, key_size = 64)
        key = [salt.to_s, key_size]
        @cache[key] ||= OpenSSL::KDF.pbkdf2_hmac(
          @secret,
          salt: salt.to_s,
          iterations: @iterations,
          length: key_size,
          hash: @digest
        )
      end
    end

    # Rack interface (`Puma::Server.new(Rails.application, ...)`): lazily
    # loads `main.rb` when invoked from a test process that only required
    # `test_helper.rb`, serves `public/` static files on GET/HEAD, and
    # dispatches dynamic requests through `Main.run_rack` inside a DB lease.
    def call(env)
      unless defined?(::Main) && ::Main.respond_to?(:run_rack)
        MAIN_LOAD_MUTEX.synchronize do
          unless defined?(::Main) && ::Main.respond_to?(:run_rack)
            main_rb = File.join(Rails.root.to_s, "main.rb")
            require main_rb if File.file?(main_rb)
          end
        end
      end
      if respond_to?(:shard_resolver) && (resolver = shard_resolver) &&
         defined?(ActionDispatch::Request) && defined?(ActiveRecord::Base) &&
         ActiveRecord::Base.respond_to?(:connected_to)
        shard_req = ActionDispatch::Request.new(env.to_h, {})
        shard = resolver.call(shard_req)
        if shard
          return ActiveRecord::Base.connected_to(shard: shard) { _rh_call_inner(env) }
        end
      end
      _rh_call_inner(env)
    end

    def _rh_call_inner(env)
      verb = env["REQUEST_METHOD"].to_s
      if (verb == "GET" || verb == "HEAD") && defined?(ActionController::PublicFiles)
        file = ActionController::PublicFiles.lookup(env["PATH_INFO"].to_s)
        if !file.empty? && defined?(Rack::Files)
          return Rack::Files.new("public").call(env.merge("PATH_INFO" => ActionDispatch::Router.escape_path(file)))
        end
      end
      Db.with_connection { ::Main.run_rack(env) }
    end

    module RouteSet
      # `ActionDispatch::Request::HTTP_METHODS`, in the Rails order.
      HTTP_METHODS = %w[
        OPTIONS GET HEAD POST PUT DELETE TRACE CONNECT
        PROPFIND PROPPATCH MKCOL COPY MOVE LOCK UNLOCK
        VERSION-CONTROL REPORT CHECKOUT CHECKIN UNCHECKOUT MKWORKSPACE UPDATE LABEL MERGE BASELINE-CONTROL MKACTIVITY
        ORDERPATCH ACL SEARCH MKCALENDAR PATCH
      ].freeze

      # The Rails paths of the Active Storage controllers that
      # `ActiveStorage::Routes.table` names. The emitted
      # `RouteTable::CONTROLLER_PATHS` holds the app's namespaced ones.
      CONTROLLER_PATHS = {
        active_storage_blobs_redirect: "active_storage/blobs/redirect",
        active_storage_blobs_proxy: "active_storage/blobs/proxy",
        active_storage_representations_redirect: "active_storage/representations/redirect",
        active_storage_disk: "active_storage/disk",
        active_storage_direct_uploads: "active_storage/direct_uploads"
      }.freeze

      def self.url_helpers
        UrlHelpers
      end

      def self.draw_paths
        if defined?(::Rails) && ::Rails.respond_to?(:root)
          [::Rails.root.join("config/routes")]
        else
          []
        end
      end

      class NamedRouteCollection
        include Enumerable

        def initialize(entries = nil)
          @entries = entries.nil? ? discover_app_named_routes : entries
        end

        def key?(name)
          @entries.key?(name.to_sym)
        end
        alias_method :include?, :key?
        alias_method :has_key?, :key?

        def [](name)
          @entries[name.to_sym]
        end

        def names
          @entries.keys
        end

        def routes
          @entries
        end

        def helper_names
          @entries.keys.flat_map { |n| ["#{n}_path", "#{n}_url"] }
        end

        def each(&block)
          @entries.each(&block)
        end

        def length
          @entries.length
        end
        alias_method :size, :length

        def empty?
          @entries.empty?
        end

        private

        INTERNAL_HELPERS = %i[
          routes url_for query_suffix query_value
          _append_extra_query _url_for_path
        ].freeze

        ACTIVE_STORAGE_NAMED_ROUTES = %i[
          rails_blob
          rails_direct_uploads
          rails_storage_proxy
          rails_storage_redirect
          rails_representation
          rails_service_blob
          rails_service_blob_proxy
          rails_blob_representation
          rails_blob_representation_proxy
          rails_disk_service
          update_rails_disk_service
        ].freeze

        def discover_app_named_routes
          found = {}
          blocked_names = {}
          table = begin
            RouteSet.send(:drawn_table)
          rescue StandardError
            []
          end
          if defined?(::RouteTable) && ::RouteTable.const_defined?(:NAMED_ROUTES, false)
            env_guard_chains = ::RouteTable.const_defined?(:ENV_GUARD_CHAINS, false) ? ::RouteTable::ENV_GUARD_CHAINS : {}
            ::RouteTable::NAMED_ROUTES.each do |name_str, meta|
              sym = name_str.to_sym
              verb, spec, ctrl, act = meta
              spec_bare = spec.to_s.sub(/\(\.:format\)\z/, "")
              matching = table.select do |r|
                r.action.to_s == act.to_s &&
                  (r.pattern.to_s == spec_bare || r.pattern.to_s == spec.to_s) &&
                  (verb.to_s.empty? || r.verb.to_s == verb.to_s || r.verb.to_s == "ANY")
              end
              has_env_guards = if env_guard_chains.is_a?(Hash)
                !env_guard_chains.empty? && matching.all? { |r| r.respond_to?(:guard) && env_guard_chains.key?(r.guard) }
              else
                !env_guard_chains.empty? && matching.all? { |r| r.respond_to?(:guard) && env_guard_chains.include?(r.guard) }
              end
              if !matching.empty? && has_env_guards
                any_open = matching.any? do |r|
                  if env_guard_chains.is_a?(Hash)
                    idxs = env_guard_chains[r.guard]
                    if defined?(::RoundhouseRouteGuards) && idxs.is_a?(Array)
                      idxs.all? do |gi|
                        meth = :"guard_#{gi}"
                        !::RoundhouseRouteGuards.respond_to?(meth) || ::RoundhouseRouteGuards.public_send(meth, nil)
                      end
                    else
                      !defined?(::RouteTable) || !::RouteTable.respond_to?(:guard_allows) || ::RouteTable.guard_allows(r.guard, nil)
                    end
                  else
                    !defined?(::RouteTable) || !::RouteTable.respond_to?(:guard_allows) || ::RouteTable.guard_allows(r.guard, nil)
                  end
                end
                unless any_open
                  blocked_names[sym] = true
                  next
                end
              end
              defaults = ctrl.to_s.empty? ? {} : { controller: ctrl.to_s, action: act.to_s }
              found[sym] = RouteDescriptor.new(verb.to_s, RoutePathSpec.new(spec.to_s), defaults, name_str.to_s, false)
            end
          end
          as_table = defined?(ActiveStorage::Routes) && ActiveStorage::Routes.respond_to?(:table) ? ActiveStorage::Routes.table : []
          if defined?(::RouteHelpers)
            ::RouteHelpers.singleton_methods(false).each do |meth|
              next if INTERNAL_HELPERS.include?(meth)
              s = meth.to_s
              next unless s.end_with?("_path")
              stem = s[0...-5]
              next if stem.empty? || stem.start_with?("_")
              sym = stem.to_sym
              next if found.key?(sym) || blocked_names[sym]
              next if as_table.empty? && ACTIVE_STORAGE_NAMED_ROUTES.include?(sym)
              found[sym] = RouteDescriptor.new("", RoutePathSpec.new(""), {}, sym.to_s, ACTIVE_STORAGE_NAMED_ROUTES.include?(sym))
            end
          end
          found
        end
      end

      def self.named_routes
        NamedRouteCollection.new
      end

      RoutePathSpec = Struct.new(:spec) do
        def names
          _scan_segments[0]
        end

        def required_names
          all, optional = _scan_segments
          all - optional
        end

        private

        def _scan_segments
          s = spec.to_s
          all = []
          optional = []
          depth = 0
          i = 0
          len = s.length
          while i < len
            ch = s[i]
            if ch == "("
              depth += 1
              i += 1
            elsif ch == ")"
              depth -= 1 if depth > 0
              i += 1
            elsif ch == "/" || ch == "." || ch == "|"
              i += 1
            elsif (ch == ":" || ch == "*") && (m = s.match(/\G\w+/, i + 1))
              name = m[0]
              all << name
              optional << name if depth > 0
              i = m.end(0)
            elsif (m = s.match(/\G(?:[\w%\-~!$&'*+,;=@]|\\[:()])+/, i))
              i = m.end(0)
            else
              i += 1
            end
          end
          [all, optional]
        end
      end
      RouteDescriptor = Struct.new(:verb, :path, :defaults, :name, :internal)

      # Rails' `Rails.application.routes.routes` enumerable of route objects
      # exposing `verb`, `path.spec.to_s`, `defaults` (`{ controller:, action: }`),
      # `name`, and `internal`.
      def self.routes
        (drawn_table + ActiveStorage::Routes.table).map do |route|
          ctrl = CONTROLLER_PATHS[route.controller] ||
                 (defined?(::RouteTable) && ::RouteTable.const_defined?(:CONTROLLER_PATHS) ? ::RouteTable::CONTROLLER_PATHS[route.controller] : nil) ||
                 route.controller.to_s
          defaults = if route.controller == :roundhouse_redirects
            {}
          else
            { controller: ctrl, action: route.action.to_s }
          end
          spec_str = route.pattern.to_s
          spec_str = "#{spec_str}(.:format)" unless spec_str.include?("(.:format)")
          RouteDescriptor.new(
            route.verb.to_s,
            RoutePathSpec.new(spec_str),
            defaults,
            nil,
            route.controller.to_s.start_with?("active_storage_")
          )
        end
      end

      # Rails' `recognize_path` for one path. The result has Symbol
      # keys and String values: `:controller`, `:action`, each dynamic
      # segment, and `:format` last. `:controller` is the Rails path of
      # a namespaced or Active Storage controller (`"admin/posts"`), and
      # the router symbol of any other controller.
      # `environment[:method]` is the verb, a Symbol or a String in any
      # case, and GET is the default. Other keys have no effect.
      def self.recognize_path(path, environment = {})
        # Rails normalizes a path, but not a full URL. The error message
        # shows the result.
        path = normalize_path(path) unless path.to_s.include?("://")
        # Rack's `MockRequest.env_for` reads the request path with this
        # parser. The query and the fragment have no effect. The router
        # ignores host and subdomain constraints, so the host has no
        # effect either.
        begin
          uri = URI::Parser.new.parse(path)
        rescue URI::InvalidURIError => e
          raise ActionController::RoutingError, e.message
        end
        request_path = uri.path.to_s
        request_path = "/#{request_path}" unless request_path.start_with?("/")
        verb = (environment[:method] || "GET").to_s.upcase
        # Rails checks the verb after it parses the path and before it
        # matches. The check also keeps out "ANY", which the router uses
        # for a `via: :all` route.
        unless HTTP_METHODS.include?(verb)
          accepted = "#{HTTP_METHODS[0...-1].join(", ")}, and #{HTTP_METHODS.last}"
          raise ActionController::UnknownHttpMethod, "#{verb}, accepted HTTP methods are #{accepted}"
        end
        # Rails asks a route's request constraints with a mock request (`Rack::MockRequest.env_for`).
        asked = ActionDispatch::Request.for({ "HTTP_HOST" => "example.org", "REQUEST_METHOD" => verb, "PATH_INFO" => request_path }, {})
        asked.format = ActionDispatch::MimeNegotiation.format_name(request_path.split("/").last.to_s.include?(".") ? request_path.split("/").last.to_s.split(".").last.to_s : "", "", "", "")
        matched = defined?(::RouteTable) ? ::RouteTable.match_asking(verb, request_path, table, asked) : ActionDispatch::Router.match(verb, request_path, table)
        # The router ignores a trailing slash. Rails does not normalize
        # the path of a full URL, so there a trailing slash matches no
        # route without a glob. On a glob route, Rails keeps the slash in
        # the glob value. The match result does not show a glob, so this
        # method gives no match for that case too.
        matched = nil if request_path != "/" && request_path.end_with?("/")
        raise ActionController::RoutingError, "No route matches #{path.inspect}" if matched.nil?

        params = matched.path_params.dup
        defaults = {}
        ::RouteTable.route_defaults(matched.defaults, defaults, matched.path_params) if defined?(::RouteTable)
        defaults.each { |name, value| params[name] = value.is_a?(String) ? URI::RFC2396_PARSER.unescape(value.b) : value }
        controller = CONTROLLER_PATHS[matched.controller] ||
                     (defined?(::RouteTable) ? ::RouteTable::CONTROLLER_PATHS[matched.controller] : nil)
        recognized = { controller: controller || matched.controller.to_s, action: matched.action.to_s }
        params.each { |name, value| recognized[name.to_sym] = value unless name == "format" }
        recognized[:format] = params["format"] if params.key?("format")
        recognized
      end

      # `ActionDispatch::Journey::Router::Utils.normalize_path`: one
      # leading slash, no doubled slashes, no trailing slash, and an
      # uppercase percent-encoded octet.
      def self.normalize_path(path)
        normalized = "/#{path}".squeeze("/")
        return normalized if normalized == "/"

        normalized.delete_suffix("/").gsub(/(%[a-f0-9]{2})/) { $1.upcase }
      end
      private_class_method :normalize_path

      # The table that the dispatcher composes, built once.
      # `RouteTable.table` makes new Route objects on each call. The
      # routes emit defines `RouteTable.root` only for an app with a
      # root route, and no `RouteTable` for an app that draws none (Core
      # keeps its routes in component files). Rails `recognize_path` skips
      # a redirect route and tries the later routes, so the table leaves
      # the redirect routes out.
      def self.table
        @table ||= (drawn_table + ActiveStorage::Routes.table)
                   .reject { |route| route.controller == :roundhouse_redirects }
      end

      def self.drawn_table
        return [] unless defined?(::RouteTable)

        (::RouteTable.respond_to?(:root) ? [::RouteTable.root] : []) + ::RouteTable.table
      end
      private_class_method :drawn_table
    end

    # `Rails.application.routes.url_helpers`: the module an app extends or
    # includes to get the named route helpers. Every `<name>_path` the
    # emitted RouteHelpers answers is answered here too, and `<name>_url`
    # is that path under `protocol://host[:port]`, so a call on the module
    # (`UrlHelpers.posts_path`) and one through a class or singleton that
    # includes it agree. A name no drawn route explains is a NoMethodError
    # as in Rails.
    module UrlHelpers
      module Dispatch
        URL_KEYS = %i[host protocol port only_path].freeze

        def method_missing(name, *args, **kwargs, &block)
          text = name.to_s
          return super unless text.end_with?("_path", "_url")
          path_name = text.end_with?("_url") ? "#{text.delete_suffix("_url")}_path" : text
          return super unless defined?(::RouteHelpers) && ::RouteHelpers.respond_to?(path_name)

          path = ::RouteHelpers.public_send(path_name, *args, **kwargs.reject { |key, _| URL_KEYS.include?(key) })
          return path if text == path_name || kwargs[:only_path]
          host = kwargs[:host]
          raise ArgumentError, "Missing host to link to! Please provide the :host parameter, set default_url_options[:host], or set :only_path to true" if host.nil?
          port = kwargs[:port] ? ":#{kwargs[:port]}" : ""
          "#{kwargs[:protocol] || "http"}://#{host}#{port}#{path}"
        end

        def respond_to_missing?(name, include_private = false)
          text = name.to_s
          return super unless text.end_with?("_path", "_url")
          path_name = text.end_with?("_url") ? "#{text.delete_suffix("_url")}_path" : text
          (defined?(::RouteHelpers) && ::RouteHelpers.respond_to?(path_name)) || super
        end
      end
      include Dispatch
      extend Dispatch

      def self.root_url(**kwargs)
        opts = kwargs.key?(:host) || kwargs[:only_path] ? kwargs : { host: "localhost", protocol: "http" }.merge(kwargs)
        method_missing(:root_url, **opts)
      end
    end
  end

  class ConfigXProxy < ActiveSupport::OrderedOptions
    UNSET = Object.new.freeze
    private_constant :UNSET

    def initialize(app, raw_hash = nil)
      super()
      @__app = app
      @__raw_keys = raw_hash.is_a?(Hash) ? raw_hash.keys.map(&:to_sym) : []
    end

    def _dynamic_stubs
      Thread.current[:__rh_config_x_dynamic_stubs] ||= {}
    end

    def [](key)
      sym = key.to_sym
      getter = :"x_#{sym}"
      return @__app.public_send(getter) if @__app.respond_to?(getter)
      stubs = _dynamic_stubs
      if stubs.key?(sym)
        entry = stubs[sym]
        return entry.respond_to?(:call) ? entry.call : entry
      end
      dyn = Rails::Application.dynamic_config_x
      return dyn[sym] if dyn.key?(sym)
      nil
    end

    def []=(key, value)
      sym = key.to_sym
      setter = :"x_#{sym}="
      @__app.public_send(setter, value) if @__app.respond_to?(setter)
      Rails::Application.dynamic_config_x[sym] = value
      value
    end

    def key?(key)
      sym = key.to_sym
      @__app.respond_to?(:"x_#{sym}") || _dynamic_stubs.key?(sym) || Rails::Application.dynamic_config_x.key?(sym)
    end
    alias_method :has_key?, :key?
    alias_method :include?, :key?

    def fetch(key, default = UNSET, &block)
      return self[key] if key?(key)
      return block.call(key) if block
      return default unless default.equal?(UNSET)
      raise KeyError.new("key not found: #{key.inspect}", receiver: self, key: key)
    end

    def dig(key, *rest)
      val = self[key]
      return val if rest.empty? || val.nil?
      raise TypeError, "#{val.class} does not have #dig method" unless val.respond_to?(:dig)
      val.dig(*rest)
    end

    def to_h
      out = {}
      @__raw_keys.each { |k| out[k] = self[k] }
      Rails::Application.dynamic_config_x.each_key { |k| out[k] = self[k] }
      _dynamic_stubs.each_key { |k| out[k] = self[k] }
      out
    end
    alias_method :to_hash, :to_h

    def method_missing(name, *args, &block)
      str = name.to_s
      if str.end_with?("=")
        key = str.chomp("=")
        self[key] = args.first
      elsif str.end_with?("?") && args.empty? && block.nil?
        key = str.chomp("?")
        val = self[key]
        !val.nil? && val != false && !(val.respond_to?(:empty?) && val.empty?)
      elsif str.end_with?("!")
        super
      elsif args.empty? && block.nil?
        sym = str.to_sym
        return self[sym] if key?(sym)
        nil
      else
        super
      end
    end

    def respond_to_missing?(name, include_private = false)
      key = name.to_s.chomp("=").chomp("?")
      key?(key) || super
    end

    def stub(name, val_or_callable, *block_args, **block_kwargs, &block)
      getter = :"x_#{name}"
      if @__app.respond_to?(getter)
        app_class = @__app.class
        seq = ($__minitest_stub_seq = ($__minitest_stub_seq || 0) + 1)
        backup = :"__rh_config_x_stub_#{name}_#{seq}"
        app_class.alias_method(backup, getter)
        app_class.define_method(getter) do |*a, **kw, &blk|
          if val_or_callable.respond_to?(:call)
            kw.empty? ? val_or_callable.call(*a, &blk) : val_or_callable.call(*a, **kw, &blk)
          else
            if blk
              block_kwargs.empty? ? blk.call(*block_args) : blk.call(*block_args, **block_kwargs)
            end
            val_or_callable
          end
        end
        begin
          return super(name, val_or_callable, *block_args, **block_kwargs, &block)
        ensure
          app_class.alias_method(getter, backup)
          app_class.remove_method(backup)
        end
      end
      sym = name.to_sym
      stubs = _dynamic_stubs
      had_prev = stubs.key?(sym)
      prev = stubs[sym]
      stubs[sym] = if val_or_callable.respond_to?(:call)
        -> { val_or_callable.call(*block_args, **block_kwargs) }
      else
        val_or_callable
      end
      begin
        super
      ensure
        if had_prev
          stubs[sym] = prev
        else
          stubs.delete(sym)
        end
      end
    end
  end

  module ConfigXOverlay
    def x
      raw = defined?(super) ? super : {}
      ConfigXProxy.new(self, raw)
    end
  end

  # CRuby/JRuby ActionMailer options object on `Rails.application.config.action_mailer`.
  # Singleton per process so test stubs (`config.action_mailer.stub(:default_url_options, ...)`)
  # apply across repeated `Rails.application.config` reads and also intercept
  # compile-time lowered `Rails.application.action_mailer_default_url_options` calls.
  class ActionMailerOptions
    def self.shared
      @shared ||= new
    end

    def default_url_options
      Rails.application.action_mailer_default_url_options
    end

    def default_url_options=(value)
      Thread.current[:__rh_action_mailer_default_url_options] = [-> { value }]
      value
    end

    def delivery_method
      Rails.application.action_mailer_delivery_method
    end

    def smtp_settings
      Rails.application.action_mailer_smtp_settings
    end

    def raise_delivery_errors
      Rails.application.action_mailer_raise_delivery_errors
    end

    def perform_deliveries
      Rails.application.action_mailer_perform_deliveries
    end

    def stub(name, val_or_callable, *block_args, **block_kwargs, &block)
      return super unless name.to_sym == :default_url_options
      prev = Thread.current[:__rh_action_mailer_default_url_options]
      getter = if val_or_callable.respond_to?(:call)
        -> { val_or_callable.call(*block_args, **block_kwargs) }
      else
        -> { val_or_callable }
      end
      Thread.current[:__rh_action_mailer_default_url_options] = [getter]
      begin
        super
      ensure
        Thread.current[:__rh_action_mailer_default_url_options] = prev
      end
    end
  end

  class FrameworkConfig
    def x
      Rails.application.x
    end

    def action_mailer
      ActionMailerOptions.shared
    end

    def exceptions_app
      app = Rails.application
      if app.instance_variable_defined?(:@_rh_exceptions_app)
        val = app.instance_variable_get(:@_rh_exceptions_app)
        return val unless val.nil?
      end
      app.respond_to?(:exceptions_app) ? app.exceptions_app : nil
    end

    def exceptions_app=(val)
      Rails.application.instance_variable_set(:@_rh_exceptions_app, val)
    end
  end

  module ActionMailerStubOverride
    def action_mailer_default_url_options
      override = Thread.current[:__rh_action_mailer_default_url_options]
      return override.first.call unless override.nil?
      defined?(super) ? super : {}
    end
  end

  module CredentialsOverlay
    def credentials
      Rails::Application.shared_credentials { super }
    end
  end

  Application.prepend(ConfigXOverlay)
  Application.prepend(ActionMailerStubOverride)
  Application.prepend(CredentialsOverlay)
end

module ActionView
  module ViewHelpers
    # Extend `url_for_options(path, options)` on CRuby/JRuby via prepend
    # (load-order independent of `action_view/view_helpers_ext.rb`) so dynamic
    # `**options` calls append extra query params and `:anchor` via
    # `RouteHelpers._append_extra_query` and honor `only_path: true`.
    module UrlForOptionsQueryExt
      def url_for_options(path, options)
        if options.is_a?(Hash) && !options.empty?
          if defined?(::RouteHelpers) && ::RouteHelpers.respond_to?(:_append_extra_query)
            path = ::RouteHelpers._append_extra_query(path, options, true)
          end
          return path if options[:only_path]
        end
        super(path, options)
      end
    end

    singleton_class.prepend(UrlForOptionsQueryExt)
  end
end

# CRuby `ActionDispatch::Routing::RouteSet` drawing support so tools/tests that
# instantiate `ActionDispatch::Routing::RouteSet.new`, assign `draw_paths =`,
# and call `draw { draw :fragment }` can inspect drawn `routes` and `named_routes`.
module ActionDispatch
  module Routing
    class RouteSet
      attr_writer :draw_paths

      def draw_paths
        @draw_paths ||= []
      end

      def routes
        @drawn_routes || Rails::Application::RouteSet.routes
      end

      def named_routes
        if @drawn_named_routes
          Rails::Application::RouteSet::NamedRouteCollection.new(@drawn_named_routes)
        else
          Rails::Application::RouteSet.named_routes
        end
      end

      def draw(&block)
        @drawn_routes = []
        @drawn_named_routes = {}
        mapper = RouteMapper.new(self, @drawn_routes, @drawn_named_routes)
        mapper.instance_eval(&block) if block
        self
      end

      class RouteMapper
        RESOURCE_ACTIONS = {
          index:   ["GET",    "",      false],
          new:     ["GET",    "/new",  false],
          create:  ["POST",   "",      false],
          show:    ["GET",    "/:id",  true],
          edit:    ["GET",    "/:id/edit", true],
          update:  ["PATCH",  "/:id",  true],
          destroy: ["DELETE", "/:id",  true]
        }.freeze

        SINGULAR_ACTIONS = {
          new:     ["GET",    "/new"],
          create:  ["POST",   ""],
          show:    ["GET",    ""],
          edit:    ["GET",    "/edit"],
          update:  ["PATCH",  ""],
          destroy: ["DELETE", ""]
        }.freeze

        def initialize(route_set, routes, named_routes)
          @route_set = route_set
          @routes = routes
          @named_routes = named_routes
          @scopes = [{ path: "", module: nil, as: nil, controller: nil, defaults: {} }]
          @concerns = {}
        end

        def draw(name)
          filename = "#{name}.rb"
          path = @route_set.draw_paths.map { |dir| File.join(dir.to_s, filename) }.find { |p| File.file?(p) }
          raise ArgumentError, "Your router tried to #draw the external file #{filename}, but the file was not found in: #{@route_set.draw_paths.inspect}" unless path
          instance_eval(File.read(path), path, 1)
        end

        def root(to = nil, **opts)
          target = to.is_a?(Hash) ? to[:to] : (to || opts[:to])
          add_route("GET", "/", to: target, as: opts[:as] || :root, **opts)
        end

        %w[get post patch put delete].each do |verb|
          define_method(verb) do |*args, **opts|
            define_http_verb(verb.upcase, args, opts)
          end
        end

        def match(*args, **opts)
          via = opts[:via]
          verbs = if via == :all || via.nil?
            ["ANY"]
          else
            Array(via).map { |v| v.to_s.upcase }
          end
          verbs.each { |v| define_http_verb(v, args, opts) }
        end

        def scope(*args, **opts, &block)
          path_part = args.first.is_a?(String) || args.first.is_a?(Symbol) ? args.first.to_s : opts[:path].to_s
          with_scope(
            path: path_part,
            module: opts[:module],
            as: opts[:as],
            controller: opts[:controller],
            defaults: opts[:defaults] || {},
            &block
          )
        end

        def namespace(name, **opts, &block)
          seg = name.to_s
          with_scope(
            path: opts.key?(:path) ? opts[:path].to_s : seg,
            module: opts.key?(:module) ? opts[:module] : seg,
            as: opts.key?(:as) ? opts[:as] : seg,
            controller: opts[:controller],
            defaults: opts[:defaults] || {},
            &block
          )
        end

        def controller(name, **opts, &block)
          with_scope(controller: name.to_s, defaults: opts[:defaults] || {}, &block)
        end

        def defaults(hash = {}, &block)
          with_scope(defaults: hash, &block)
        end

        def constraints(_constraints = nil, **_opts, &block)
          instance_eval(&block) if block
        end

        def concern(name, callable = nil, &block)
          @concerns[name.to_sym] = callable || block
        end

        def concerns(*names, **opts)
          names.flatten.each do |name|
            c = @concerns[name.to_sym]
            next unless c
            if c.is_a?(Proc)
              instance_exec(opts, &c)
            elsif c.respond_to?(:call)
              c.call(self, opts)
            end
          end
        end

        def resources(*names, **opts, &block)
          draw_one = -> {
            names.each do |raw_name|
              res = raw_name.to_s
              seg = opts.key?(:path) ? opts[:path].to_s : res
              ctrl = opts[:controller] ? qualify_controller(opts[:controller]) : qualify_controller(res)
              param = (opts[:param] || :id).to_s
              actions = filter_actions(RESOURCE_ACTIONS.keys, opts)
              as_name = opts.key?(:as) ? opts[:as] : res
              actions.each do |act|
                verb, suffix, _member = RESOURCE_ACTIONS[act]
                actual_suffix = suffix.gsub(":id", ":#{param}")
                full_path = join_paths(current_path, seg, actual_suffix)
                route_name = resource_route_name(act, as_name, false)
                record_route(verb, full_path, ctrl, act.to_s, route_name, opts[:defaults])
                if act == :update
                  record_route("PUT", full_path, ctrl, act.to_s, nil, opts[:defaults])
                end
              end
              if block || opts[:concerns]
                singular = singularize_segment(res)
                nested_param = ":#{singular}_#{param}"
                with_scope(
                  path: join_paths(seg, nested_param),
                  as: opts.key?(:as) ? singularize_segment(opts[:as].to_s) : singular,
                  defaults: opts[:defaults],
                  resolved_controller: ctrl,
                  resource_controller: ctrl,
                  resource_base: join_paths(current_path, seg),
                  resource_member: join_paths(current_path, seg, ":#{param}")
                ) do
                  concerns(*Array(opts[:concerns])) if opts[:concerns]
                  instance_eval(&block) if block
                end
              end
            end
          }
          if opts[:module]
            with_scope(module: opts[:module], &draw_one)
          else
            draw_one.call
          end
        end

        def resource(*names, **opts, &block)
          draw_one = -> {
            names.each do |raw_name|
              res = raw_name.to_s
              seg = opts.key?(:path) ? opts[:path].to_s : res
              ctrl = opts[:controller] ? qualify_controller(opts[:controller]) : qualify_controller(pluralize_segment(res))
              actions = filter_actions(SINGULAR_ACTIONS.keys, opts)
              as_name = opts.key?(:as) ? opts[:as] : res
              actions.each do |act|
                verb, suffix = SINGULAR_ACTIONS[act]
                full_path = join_paths(current_path, seg, suffix)
                route_name = resource_route_name(act, as_name, true)
                record_route(verb, full_path, ctrl, act.to_s, route_name, opts[:defaults])
                if act == :update
                  record_route("PUT", full_path, ctrl, act.to_s, nil, opts[:defaults])
                end
              end
              if block || opts[:concerns]
                with_scope(
                  path: seg,
                  as: as_name,
                  defaults: opts[:defaults],
                  resolved_controller: ctrl,
                  resource_controller: ctrl,
                  resource_base: join_paths(current_path, seg),
                  resource_member: join_paths(current_path, seg)
                ) do
                  concerns(*Array(opts[:concerns])) if opts[:concerns]
                  instance_eval(&block) if block
                end
              end
            end
          }
          if opts[:module]
            with_scope(module: opts[:module], &draw_one)
          else
            draw_one.call
          end
        end

        def member(&block)
          cur = @scopes.last
          with_scope(absolute_path: cur[:resource_member] || current_path, resolved_controller: cur[:resource_controller], &block)
        end

        def collection(&block)
          cur = @scopes.last
          with_scope(absolute_path: cur[:resource_base] || current_path, resolved_controller: cur[:resource_controller], &block)
        end

        def mount(*_args, **_opts); nil; end
        def direct(*_args, **_opts, &_block); nil; end
        def resolve(*_args, **_opts, &_block); nil; end
        def redirect(*_args, **_opts, &_block); :__rh_redirect; end

        private

        def define_http_verb(verb, args, opts)
          if args.first.is_a?(Hash)
            args.first.each do |path_key, target|
              add_route(verb, path_key.to_s, to: target, **opts)
            end
            return
          end
          path_arg = args.first.to_s
          add_route(verb, path_arg, **opts)
        end

        def add_route(verb, raw_path, **opts)
          target = opts[:to]
          return if target == :__rh_redirect
          if target.is_a?(String) && target.include?("#")
            ctrl, act = target.split("#", 2)
            ctrl = qualify_controller(ctrl)
          elsif opts[:controller] || opts[:action]
            ctrl = opts[:controller] ? qualify_controller(opts[:controller].to_s) : current_controller
            act = (opts[:action] || raw_path.split("/").last).to_s
          elsif current_controller
            ctrl = current_controller
            act = raw_path.delete_prefix("/").tr("/", "_")
          else
            parts = raw_path.delete_prefix("/").split("/")
            ctrl = qualify_controller(parts[0].to_s)
            act = (parts[1] || "index").to_s
          end
          full_path = join_paths(current_path, raw_path)
          name = opts[:as] ? qualify_as(opts[:as].to_s) : nil
          record_route(verb, full_path, ctrl, act, name, opts[:defaults])
        end

        def record_route(verb, path, ctrl, act, name, extra_defaults)
          clean_path = path.empty? ? "/" : path
          clean_path = "/#{clean_path}" unless clean_path.start_with?("/")
          spec_str = clean_path.include?("(.:format)") ? clean_path : "#{clean_path}(.:format)"
          defs = current_defaults.merge(extra_defaults.is_a?(Hash) ? extra_defaults : {})
          defs = defs.merge(controller: ctrl.to_s, action: act.to_s) unless ctrl.to_s.empty?
          desc = Rails::Application::RouteSet::RouteDescriptor.new(
            verb.to_s,
            Rails::Application::RouteSet::RoutePathSpec.new(spec_str),
            defs,
            name ? name.to_s : nil,
            false
          )
          @routes << desc
          @named_routes[name.to_sym] = desc if name && !name.to_s.empty?
        end

        def filter_actions(all, opts)
          list = all
          if opts[:only]
            wanted = Array(opts[:only]).map(&:to_sym)
            list = list.select { |a| wanted.include?(a) }
          end
          if opts[:except]
            skipped = Array(opts[:except]).map(&:to_sym)
            list = list.reject { |a| skipped.include?(a) }
          end
          list
        end

        def with_scope(path: nil, absolute_path: nil, module: nil, as: nil, controller: nil, resolved_controller: nil, defaults: nil, resource_controller: nil, resource_base: nil, resource_member: nil)
          parent = @scopes.last
          new_path = if absolute_path
            absolute_path
          elsif path && !path.empty?
            join_paths(parent[:path], path)
          else
            parent[:path]
          end
          new_mod = if binding.local_variable_get(:module)
            mod_str = binding.local_variable_get(:module).to_s
            parent[:module] ? "#{parent[:module]}/#{mod_str}" : mod_str
          else
            parent[:module]
          end
          new_as = if as
            parent[:as] ? "#{parent[:as]}_#{as}" : as.to_s
          else
            parent[:as]
          end
          new_controller = if resolved_controller
            resolved_controller
          elsif controller
            qualify_controller_with(controller, new_mod)
          else
            parent[:controller]
          end
          @scopes.push(
            path: new_path,
            module: new_mod,
            as: new_as,
            controller: new_controller,
            defaults: defaults ? parent[:defaults].merge(defaults) : parent[:defaults],
            resource_controller: resource_controller || parent[:resource_controller],
            resource_base: resource_base || parent[:resource_base],
            resource_member: resource_member || parent[:resource_member]
          )
          yield
        ensure
          @scopes.pop
        end

        def current_path; @scopes.last[:path]; end
        def current_module; @scopes.last[:module]; end
        def current_as; @scopes.last[:as]; end
        def current_controller; @scopes.last[:controller]; end
        def current_defaults; @scopes.last[:defaults]; end

        def qualify_controller_with(ctrl, mod)
          str = ctrl.to_s
          return str.delete_prefix("/") if str.start_with?("/")
          mod ? "#{mod}/#{str}" : str
        end

        def qualify_controller(ctrl)
          qualify_controller_with(ctrl, current_module)
        end

        def qualify_as(name)
          current_as ? "#{current_as}_#{name}" : name
        end

        def resource_route_name(act, base, singular)
          return nil if base.nil? || base == false
          b = base.to_s
          case act
          when :index then qualify_as(b)
          when :new then "new_#{qualify_as(singular ? b : singularize_segment(b))}"
          when :edit then "edit_#{qualify_as(singular ? b : singularize_segment(b))}"
          when :show then qualify_as(singular ? b : singularize_segment(b))
          when :create then singular ? qualify_as(b) : nil
          else nil
          end
        end

        def join_paths(*parts)
          cleaned = parts.map { |p| p.to_s.gsub(%r{\A/+|/+\z}, "") }.reject(&:empty?)
          cleaned.empty? ? "/" : "/#{cleaned.join("/")}"
        end

        def singularize_segment(word)
          return word.singularize if word.respond_to?(:singularize)
          word.end_with?("s") ? word[0...-1] : word
        end

        def pluralize_segment(word)
          return word.pluralize if word.respond_to?(:pluralize)
          word.end_with?("s") ? word : "#{word}s"
        end
      end
    end
  end
end

begin
  require "net/smtp"
rescue LoadError
end

if defined?(Rails::FrameworkConfig)
  module Rails
    class FrameworkConfig
      IMPLICIT_CONVERSIONS = %w[
        to_ary to_a to_hash to_h to_str to_s to_int to_i to_proc to_io
        to_regexp marshal_dump marshal_load _dump _load
      ].freeze

      def self._rh_custom_settings
        @_rh_custom_settings ||= {}
      end

      def method_missing(name, *args, &block)
        str = name.to_s
        return super if IMPLICIT_CONVERSIONS.include?(str)
        settings = self.class._rh_custom_settings
        if str.length > 1 && str.end_with?("=") && args.length == 1 && !block
          settings[str.chop] = args[0]
        elsif args.empty? && !block && !str.end_with?("?", "!") && settings.key?(str)
          settings[str]
        else
          super
        end
      end

      def respond_to_missing?(name, include_private = false)
        str = name.to_s
        (!str.end_with?("=", "?", "!") && !IMPLICIT_CONVERSIONS.include?(str) && self.class._rh_custom_settings.key?(str)) || super
      end
    end
  end
end
