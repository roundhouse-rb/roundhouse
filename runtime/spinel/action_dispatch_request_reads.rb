# frozen_string_literal: true
# The readers of Rails' request that neither twin of `ActionDispatch::Request` has of its own: the header readers
# (`request.origin`), Rack's names for what Rails calls otherwise (`GET`, `ip`), and predicates over the verb.
#
# Ruby family and Spinel only, beside both twins: what each reads is in the Rack env or in a reader they share.
module ActionDispatch
  class Request
    # `request.variant = :phone`, or several, the first with a template winning; nil is none.
    def variant=(value)
      names = []
      Array(value).each do |name|
        raise ArgumentError, "request.variant must be set to a Symbol or an Array of Symbols." unless name.is_a?(Symbol)
        names << name
      end
      @variant = names
      value
    end

    def variant
      @variant = [] if @variant.nil?
      @variant
    end

    # Not Rack's own walk: both leave the trusted proxies out and take the last address left.
    def ip
      remote_ip
    end

    def scheme
      protocol.delete_suffix("://")
    end

    def standard_port?
      optional_port.nil?
    end

    def port_string
      at = optional_port
      at.nil? ? "" : ":" + at.to_s
    end

    def delete?
      request_method == "DELETE"
    end

    def options?
      request_method == "OPTIONS"
    end

    def xml_http_request?
      xhr?
    end

    def GET
      query_parameters
    end

    def POST
      request_parameters
    end

    def has_header?(name)
      @env.key?(name)
    end

    def local?
      ActionDispatch::Request.loopback?(@env.fetch("REMOTE_ADDR", "").to_s) && ActionDispatch::Request.loopback?(remote_ip.to_s)
    end

    def self.loopback?(address)
      address == "::1" || address.match?(/\A127\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\z/)
    end

    def cookies
      ActionController::CookieJar.parse_header(@env.fetch("HTTP_COOKIE", "").to_s)
    end

    def header_value(name)
      value = @env[name]
      value.nil? ? nil : value.to_s
    end

    def origin
      header_value("HTTP_ORIGIN")
    end

    def accept
      header_value("HTTP_ACCEPT")
    end

    def accept_language
      header_value("HTTP_ACCEPT_LANGUAGE")
    end

    def accept_encoding
      header_value("HTTP_ACCEPT_ENCODING")
    end

    def if_none_match
      header_value("HTTP_IF_NONE_MATCH")
    end

    def x_csrf_token
      header_value("HTTP_X_CSRF_TOKEN")
    end

    def x_forwarded_for
      header_value("HTTP_X_FORWARDED_FOR")
    end

    # Which of `available` the request asks for first, or "" (`ingest::variant_arms`, `ingest::variant_templates`).
    def requested_variant(available)
      asked = variant.find { |name| available.include?(name.to_s) }
      asked.to_s
    end
  end
end

module ActionView
  module ViewHelpers
    def self.requested_variant(available)
      request = ActionController::Current.request
      request.nil? ? "" : request.requested_variant(available)
    end
  end
end
