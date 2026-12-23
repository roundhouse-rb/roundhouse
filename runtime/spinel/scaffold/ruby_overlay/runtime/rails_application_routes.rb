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

module ActionController
  # Raised by `recognize_path` for a verb that Rails does not accept.
  # It lives in this overlay and not in runtime/ruby/, so `check` still
  # reports app code that names it. The Rails superclass is
  # `ActionControllerError`, which the runtime does not define.
  class UnknownHttpMethod < StandardError
  end
end

module Rails
  class Application
    MAIN_LOAD_MUTEX = Mutex.new

    def routes
      RouteSet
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

    def self.cached_key_generator(secret)
      if @key_generator.nil? || @key_generator_secret != secret
        snapshot = secret.dup.freeze
        @key_generator_secret = snapshot
        digest = @initializer_key_generator_digest ? "SHA1" : "SHA256"
        @key_generator = KeyGenerator.new(snapshot, digest: digest)
      end
      @key_generator
    end

    class KeyGenerator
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

      RoutePathSpec = Struct.new(:spec)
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
        URL_KEYS = %i[host protocol port only_path script_name].freeze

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
          "#{kwargs[:protocol] || "http"}://#{host}#{port}#{kwargs[:script_name]}#{path}"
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

      def self.root_url(host: "localhost", protocol: "http")
        "#{protocol}://#{host}#{RouteHelpers.root_path}"
      end
    end
  end
end
