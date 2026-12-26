# frozen_string_literal: true
require_relative "../test_helper"

# Direct unit tests for `runtime/ruby/action_dispatch/request.rb`.
#
# THE POINT OF THIS FILE IS THE CONSTRUCTOR. `Request.for` COPIES into
# `@env` and `@params` rather than assigning them (a caller's narrow
# `Hash[String, String]` literal is a real type error against the wide
# declared slot), which means it READS both before writing. An ivar the
# .rbs declares and `initialize` forgets is nil on a dynamic target and
# a null pointer under spinel AOT — `sp_StrPolyHash_set` dereferenced
# one and the whole test binary segfaulted with no output at all.
#
# It stayed invisible because the two ruby-family trees run DIFFERENT
# Request classes: the CRuby lane loads the overlay twin
# (`runtime/action_dispatch_request.rb`), so `ruby_toolchain` passed the
# same test file `spinel_toolchain` died on. This file exercises THIS
# class on both.
class ActionDispatchRequestTest < Minitest::Test
  def test_request_id_and_uuid_read_the_trusted_env
    r = ActionDispatch::Request.for({ "HTTP_X_REQUEST_ID" => "client-only" })
    assert_nil r.request_id
    assert_nil r.uuid
    r.env["action_dispatch.request_id"] = "trusted-id"
    assert_equal "trusted-id", r.request_id
    assert_equal "trusted-id", r.uuid
    r.request_id = "assigned-id"
    assert_equal "assigned-id", r.env["action_dispatch.request_id"]
    assert_equal "assigned-id", r.uuid
    assert_nil ActionDispatch::Request.new.request_id
  end

  def test_every_declared_ivar_has_a_value_after_new
    r = ActionDispatch::Request.new
    # Names from request.rbs's ivar block. A new one added there
    # without a value here is what this test is for.
    %i[
      @remote_ip @path @query_string @script_name @request_method
      @referer @host @format @body @env @user_agent @params @path_parameters
    ].each do |name|
      assert !r.instance_variable_get(name).nil?,
             "#{name} is unset after `new` — `Request.for` reads it before writing"
    end
  end

  def test_for_copies_env_and_params_rather_than_assigning
    r = ActionDispatch::Request.for({ "PATH_INFO" => "/articles" }, { "id" => "7" })
    assert_equal "/articles", r.path
    assert_equal "7", r.params["id"]
    assert_equal "/articles", r.env["PATH_INFO"]
  end

  # The default `params` is what the harness's no-params calls pass;
  # it must still leave a usable Hash behind.
  def test_for_without_params_leaves_an_empty_hash
    r = ActionDispatch::Request.for({ "REQUEST_METHOD" => "POST" })
    assert_equal({}, r.params)
    assert_equal "POST", r.request_method
  end

  def test_put_predicate_matches_only_the_put_method
    r = ActionDispatch::Request.new
    assert !r.put?

    r.request_method = "PUT"
    assert r.put?
    assert !r.get?
    assert !r.post?
    assert !r.head?

    r.request_method = "put"
    assert !r.put?
  end

  # A key missing from env falls back to the documented default, and a
  # present one is coerced to String (env holds `untyped` by contract).
  def test_missing_env_keys_take_their_defaults
    r = ActionDispatch::Request.for({})
    assert_equal "GET", r.request_method
    assert_equal "/", r.path
    assert_equal "localhost", r.host
    assert_equal "127.0.0.1", r.remote_ip
  end

  def test_headers_fetch_distinguishes_missing_default_from_nil_default
    headers = ActionDispatch::Http::Headers.new({})
    assert_raises(KeyError) { headers.fetch("X-Required") }
    assert_nil headers.fetch("X-Optional", nil)
    assert_equal "fallback", headers.fetch("X-Optional", "fallback")
  end

  # The scheme every absolute URL is built with. Behind a proxy that
  # terminated TLS (Fly, a load balancer) the connection is plain http
  # and only `X-Forwarded-Proto` says the page is https; answering http
  # there made `room_refresh_url` mixed content and the browser blocked
  # it. Rack honors the header unconfigured, so Rails does too.
  def test_the_scheme_is_https_behind_a_tls_terminating_proxy
    r = ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test", "HTTP_X_FORWARDED_PROTO" => "https" })
    assert r.ssl?
    assert_equal "https://", r.protocol
    assert_equal "https://chat.test", r.base_url
  end

  def test_the_scheme_is_http_without_tls_or_a_proxy_header
    r = ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test" })
    assert !r.ssl?
    assert_equal "http://", r.protocol
    assert_equal "http://chat.test", r.base_url
  end

  def test_headers_accept_case_insensitive_http_and_rack_names
    r = ActionDispatch::Request.for({
      "HTTP_X_CAMPFIRE_BOT_KEY" => "bot-secret",
      "CONTENT_TYPE" => "application/json",
    })
    assert_equal "bot-secret", r.headers["X-Campfire-Bot-Key"]
    assert_equal "bot-secret", r.headers["http_x_campfire_bot_key"]
    assert_equal "bot-secret", r.headers.fetch("HtTp_X_CaMpFiRe_BoT_KeY")
    assert_equal "application/json", r.headers.fetch("content-type", "missing")
    assert_equal "application/json", r.headers["content_type"]
    assert r.headers.key?("x-campfire-bot-key")
    assert !r.headers.key?("X-Missing")
  end

  def test_wire_names_are_distinct_from_trusted_env_keys
    expected = {
      "rack.session" => "HTTP_RACK.SESSION",
      "action_dispatch.foo" => "HTTP_ACTION,DISPATCH.FOO",
      "X-Test" => "HTTP_X_TEST",
      "X_Test" => "HTTP_X,TEST",
      "HTTP_ACCEPT" => "HTTP_HTTP,ACCEPT",
      "HTTPS" => "HTTP_HTTPS",
      "Server-Port" => "HTTP_SERVER_PORT",
      "content-type" => "CONTENT_TYPE",
      "cOnTeNt-LeNgTh" => "CONTENT_LENGTH",
      "Content_Length" => "HTTP_CONTENT,LENGTH",
    }
    expected.each do |name, key|
      assert_equal key, ActionDispatch::Http::Headers.env_name_from_header(name)
    end
    assert_equal "rack.session", ActionDispatch::Http::Headers.env_name("rack.session")
    assert_equal "HTTP_ACCEPT", ActionDispatch::Http::Headers.env_name(:HTTP_ACCEPT)
    assert_equal "HTTPS", ActionDispatch::Http::Headers.env_name("HTTPS")
    assert_equal "CONTENT_LENGTH", ActionDispatch::Http::Headers.env_name("Content_Length")
  end

  def test_authorization_checks_rack_and_legacy_env_keys
    assert_equal "Bearer key", ActionDispatch::Request.for(
      { "HTTP_AUTHORIZATION" => "Bearer key" }
    ).authorization
    assert_equal "Bearer legacy", ActionDispatch::Request.for(
      { "X-HTTP-AUTHORIZATION" => "Bearer legacy" }
    ).authorization
    assert_equal "Bearer rails legacy", ActionDispatch::Request.for(
      { "X-HTTP_AUTHORIZATION" => "Bearer rails legacy" }
    ).authorization
    assert_equal "Bearer underscore legacy", ActionDispatch::Request.for(
      { "X_HTTP_AUTHORIZATION" => "Bearer underscore legacy" }
    ).authorization
    assert_equal "Bearer redirect", ActionDispatch::Request.for(
      { "REDIRECT_X_HTTP_AUTHORIZATION" => "Bearer redirect" }
    ).authorization
    # Rails' X-HTTP_AUTHORIZATION wins over the supported X-HTTP-AUTHORIZATION
    # alias when both are present — Token/Basic helpers read this value.
    assert_equal "Bearer rails wins", ActionDispatch::Request.for(
      {
        "X-HTTP_AUTHORIZATION" => "Bearer rails wins",
        "X-HTTP-AUTHORIZATION" => "Bearer alias loses",
      }
    ).authorization
  end

  def test_path_parameters_are_route_only_and_indifferent
    r = ActionDispatch::Request.new
    assert !r.path_parameters.key?(:bot_key)
    r.path_parameters = { "bot_key" => "route-secret" }
    assert_equal "route-secret", r.path_parameters[:bot_key]
    assert_equal "route-secret", r.path_parameters.fetch("bot_key", "missing")
    assert !r.path_parameters.key?(:query_key)
    assert_nil r.path_parameters.fetch(:query_key, nil)
    assert_raises(KeyError) { r.path_parameters.fetch(:query_key) }
  end

  # A proxy chain lists one scheme per hop; the first is the client's.
  def test_optional_port_is_nil_at_the_schemes_standard_port
    assert_nil ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test" }).optional_port
    assert_nil ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:80" }).optional_port
    assert_nil ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:443", "HTTPS" => "on" }).optional_port
    assert_nil ActionDispatch::Request.for({ "HTTP_HOST" => "[::1]" }).optional_port
  end

  def test_optional_port_is_any_other_port
    assert_equal 3000, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:3000" }).optional_port
    assert_equal 443, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:443" }).optional_port
    assert_equal 8080, ActionDispatch::Request.for({ "HTTP_HOST" => "[::1]:8080" }).optional_port
  end

  def test_port_uses_the_host_or_scheme_default
    assert_equal 80, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test" }).port
    assert_equal 443, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test", "HTTPS" => "on" }).port
    assert_equal 3000, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:3000" }).port
    assert_equal 80, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test:80", "HTTPS" => "on" }).port
    assert_equal 80, ActionDispatch::Request.for({ "HTTP_HOST" => "[::1]" }).port
    assert_equal 8080, ActionDispatch::Request.for({ "HTTP_HOST" => "[::1]:8080" }).port
  end

  def test_port_prefers_forwarded_host_and_uses_server_port_only_without_a_host_header
    assert_equal 8443, ActionDispatch::Request.for({
      "HTTP_HOST" => "internal:3000", "HTTP_X_FORWARDED_HOST" => "first.test:81, public.test:8443"
    }).port
    assert_equal 443, ActionDispatch::Request.for({
      "HTTP_HOST" => "internal:3000", "HTTP_X_FORWARDED_HOST" => "public.test", "HTTP_X_FORWARDED_PROTO" => "https"
    }).port
    assert_equal 8123, ActionDispatch::Request.for({ "SERVER_NAME" => "chat.test", "SERVER_PORT" => "8123" }).port
    assert_equal 8123, ActionDispatch::Request.for({ "SERVER_NAME" => "[::1]", "SERVER_PORT" => "8123" }).port
    assert_equal 80, ActionDispatch::Request.for({ "HTTP_HOST" => "chat.test", "SERVER_PORT" => "8123" }).port
  end

  def test_a_public_peer_does_not_override_host_with_x_forwarded_host
    req = ActionDispatch::Request.for({
      "HTTP_HOST" => "chat.test", "HTTP_X_FORWARDED_HOST" => "evil.com", "REMOTE_ADDR" => "203.0.113.5"
    })
    assert_equal "chat.test", req.host
    blank = ActionDispatch::Request.for({
      "HTTP_HOST" => "chat.test", "HTTP_X_FORWARDED_HOST" => "evil.com", "REMOTE_ADDR" => ""
    })
    assert_equal "chat.test", blank.host
    assert_equal "http://chat.test", req.base_url
    assert_equal 80, req.port
  end

  def test_the_first_forwarded_scheme_is_the_clients
    assert ActionDispatch::Request.for({ "HTTP_X_FORWARDED_PROTO" => "https, http" }).ssl?
    assert ActionDispatch::Request.for({ "HTTPS" => "on" }).ssl?
  end

  # Rack requires `rack.url_scheme`; the other TLS keys are optional. A
  # proxy header, when present, still outranks it, as in Rack::Request.
  def test_rack_url_scheme_is_the_last_word_on_tls
    assert ActionDispatch::Request.for({ "rack.url_scheme" => "https" }).ssl?
    refute ActionDispatch::Request.for({ "rack.url_scheme" => "http" }).ssl?
    refute ActionDispatch::Request.for({}).ssl?
    refute ActionDispatch::Request.for({ "rack.url_scheme" => "https", "HTTP_X_FORWARDED_PROTO" => "http" }).ssl?
  end

  def test_remote_ip_resolves_x_forwarded_for_behind_trusted_proxies
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "172.18.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    }).remote_ip

    # Multi-hop proxy chain: rightmost non-proxy entry wins so client-prepended
    # addresses cannot override what the trusted edge proxy appended.
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "203.0.113.99, 198.51.100.7, 10.0.0.4",
    }).remote_ip

    # Dual-stack IPv4-mapped IPv6 proxy peer and IPv4:port / [IPv6]:port entries.
    assert_equal "198.51.100.8", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "::ffff:172.18.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.8:54321",
    }).remote_ip

    assert_equal "2001:db8::42", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "::1",
      "HTTP_X_FORWARDED_FOR" => "[2001:db8::42]:54321, 10.0.0.1",
    }).remote_ip

    # All-proxy chain falls back to the leftmost internal client address.
    assert_equal "10.1.2.3", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "10.1.2.3, 172.16.0.4",
    }).remote_ip
  end

  def test_a_dotted_quad_with_a_leading_zero_is_no_address
    %w[01.2.3.4 010.0.0.1 127.0.0.01 ::ffff:010.0.0.1].each do |text|
      assert_nil ActionDispatch::RemoteIp.parse(text), text
      refute ActionDispatch::RemoteIp.trusted_proxy?(text), text
    end
    assert ActionDispatch::RemoteIp.trusted_proxy?("10.0.0.0")
    assert_equal "8.8.8.8", ActionDispatch::Request.resolve_remote_ip("10.0.0.1", "8.8.8.8, 010.0.0.1, 01.2.3.4")
  end

  def test_remote_ip_reads_x_forwarded_for_whoever_connects
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "203.0.113.5",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    }).remote_ip

    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    }).remote_ip

    # Every entry a trusted proxy: the peer, when it is none.
    assert_equal "203.0.113.5", ActionDispatch::Request.resolve_remote_ip("203.0.113.5", "10.0.0.1, 192.168.1.1")
    assert_equal "10.0.0.1", ActionDispatch::Request.resolve_remote_ip("127.0.0.1", "10.0.0.1, 192.168.1.1")
  end

  # A client picks the end of its own IPv6 address, and ipaddr 1.2.8 answers `private?` for this one.
  def test_an_ipv6_client_ending_like_a_mapped_private_address_is_no_proxy
    %w[2001:db8:1:2:3:ffff:a00:1 2001:db8:1:2:3:ffff:7f00:1 2001:db8:1:2:3:ffff:a9fe:1].each do |client|
      refute ActionDispatch::RemoteIp.trusted_proxy?(client), client
      assert_equal client, ActionDispatch::Request.resolve_remote_ip("10.0.0.1", "1.1.1.1, #{client}")
    end
  end

  def test_forwarded_host_stays_trusted_when_remote_ip_resolves_to_public_client
    req = ActionDispatch::Request.for({
      "REMOTE_ADDR" => "172.18.0.1",
      "HTTP_HOST" => "internal:80",
      "HTTP_X_FORWARDED_HOST" => "vquick.v360.io",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    })
    assert_equal "198.51.100.7", req.remote_ip
    assert_equal "vquick.v360.io", req.host

    # When REMOTE_ADDR is omitted, constructors assume the loopback default peer
    # for forwarded-host checks even after X-Forwarded-For resolves remote_ip
    # to a public client address.
    for_default = ActionDispatch::Request.for({
      "HTTP_HOST" => "internal",
      "HTTP_X_FORWARDED_HOST" => "public.test",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    })
    assert_equal "198.51.100.7", for_default.remote_ip
    assert_equal "public.test", for_default.host

    test_default = ActionDispatch::TestRequest.create({
      "HTTP_HOST" => "internal",
      "HTTP_X_FORWARDED_HOST" => "public.test",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    })
    assert_equal "198.51.100.7", test_default.remote_ip
    assert_equal "public.test", test_default.host
  end

  def test_trusted_proxy_ip_uses_numeric_classification_and_rails_default_ranges
    # Hex IPv4-mapped IPv6 for 172.18.0.1 (::ffff:ac12:1) is classified numerically
    # as RFC 1918 and skipped in X-Forwarded-For just like ::ffff:172.18.0.1.
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7, ::ffff:ac12:1",
    }).remote_ip
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "0:0:0:0:0:ffff:ac12:0001",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    }).remote_ip

    # Expanded IPv6 loopback and ULA fc00::/7 are trusted; non-IP prefix lookalikes are not.
    assert ActionDispatch::RemoteIp.trusted_proxy?("0:0:0:0:0:0:0:1")
    assert ActionDispatch::RemoteIp.trusted_proxy?("fc00::1")
    assert ActionDispatch::RemoteIp.trusted_proxy?("fd12:3456::1")
    refute ActionDispatch::RemoteIp.trusted_proxy?("10.not.an.ip")
    refute ActionDispatch::RemoteIp.trusted_proxy?("172.16.999.1")
    refute ActionDispatch::RemoteIp.trusted_proxy?("fc:not-an-ip")
    refute ActionDispatch::RemoteIp.trusted_proxy?("::ffff:c633:6407")

    # Link-local ranges (169.254.0.0/16 and fe80::/10) are in Rails 8.1.4.1's
    # default ActionDispatch::RemoteIp::TRUSTED_PROXIES, while CGNAT
    # (100.64.0.0/10) and fe80::/10 boundary neighbors (fec0::1) are excluded.
    assert ActionDispatch::RemoteIp.trusted_proxy?("169.254.1.2")
    assert ActionDispatch::RemoteIp.trusted_proxy?("169.254.169.254")
    assert ActionDispatch::RemoteIp.trusted_proxy?("::ffff:169.254.1.2")
    assert ActionDispatch::RemoteIp.trusted_proxy?("fe80::1")
    assert ActionDispatch::RemoteIp.trusted_proxy?("fe90::1")
    assert ActionDispatch::RemoteIp.trusted_proxy?("febf:ffff::1")
    refute ActionDispatch::RemoteIp.trusted_proxy?("fec0::1")
    refute ActionDispatch::RemoteIp.trusted_proxy?("fe7f::1")
    refute ActionDispatch::RemoteIp.trusted_proxy?("100.64.0.1")

    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7, 169.254.1.2",
    }).remote_ip
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7, fe80::1",
    }).remote_ip
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "100.64.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    }).remote_ip
  end

  def test_remote_ip_skips_malformed_x_forwarded_for_entries
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7, unknown",
    }).remote_ip

    assert_equal "127.0.0.1", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "unknown",
    }).remote_ip

    assert_equal "10.1.2.3", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "unknown, 10.1.2.3",
    }).remote_ip

    assert_equal "10.1.2.3", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "10.1.2.3, unknown",
    }).remote_ip
  end

  def test_forwarded_host_preserves_link_local_and_cgnat_proxy_policy
    %w[169.254.1.2 fe80::1 100.64.0.1 ::ffff:100.64.0.1].each do |peer|
      req = ActionDispatch::Request.for({
        "REMOTE_ADDR" => peer,
        "HTTP_HOST" => "upstream.test",
        "HTTP_X_FORWARDED_HOST" => "public.test",
      })
      assert_equal "public.test", req.host, "expected #{peer} to honor X-Forwarded-Host"
    end

    %w[203.0.113.5 100.63.255.255 100.128.0.1 fec0::1].each do |peer|
      req = ActionDispatch::Request.for({
        "REMOTE_ADDR" => peer,
        "HTTP_HOST" => "upstream.test",
        "HTTP_X_FORWARDED_HOST" => "public.test",
      })
      assert_equal "upstream.test", req.host, "expected #{peer} to ignore X-Forwarded-Host"
    end
  end

  def test_test_request_create_does_not_stringify_unrelated_env_values
    scratch = Object.new
    scratch.define_singleton_method(:to_s) { raise "should not be called" }
    req = ActionDispatch::TestRequest.create({
      "HTTP_HOST" => "chat.test",
      "custom.scratch" => scratch,
    })
    assert_equal "chat.test", req.host
    assert_same scratch, req.env["custom.scratch"]
  end

  def test_scoped_link_local_ipv6_peer_port_validation_and_invalid_utf8_xff
    # Scoped link-local IPv6 peer is trusted; malformed or global scoped zones are not.
    req = ActionDispatch::Request.for({
      "REMOTE_ADDR" => "fe80::1%eth0",
      "HTTP_HOST" => "upstream.test",
      "HTTP_X_FORWARDED_HOST" => "public.test",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
    })
    assert_equal "public.test", req.host
    assert_equal "198.51.100.7", req.remote_ip
    refute ActionDispatch::RemoteIp.forwarded_host_peer?("fe80::1%")
    refute ActionDispatch::RemoteIp.forwarded_host_peer?("fe80::1%bad zone")
    refute ActionDispatch::RemoteIp.forwarded_host_peer?("2001:db8::1%eth0")

    # A malformed port and trailing bracket junk are skipped; a port past 65535 is dropped, as Rack drops it.
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => "198.51.100.7:99999, 192.0.2.8:bad-port, [2001:db8::42]junk",
    }).remote_ip

    # Invalid UTF-8 entries in X-Forwarded-For are skipped without raising.
    bad_utf8 = (+"198.51.100.7, \xFF, 10.0.0.4").force_encoding("UTF-8")
    assert_equal "198.51.100.7", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => bad_utf8,
    }).remote_ip

    only_bad = (+"\xFF").force_encoding("UTF-8")
    assert_equal "127.0.0.1", ActionDispatch::Request.for({
      "REMOTE_ADDR" => "127.0.0.1",
      "HTTP_X_FORWARDED_FOR" => only_bad,
    }).remote_ip
  end

  def test_rack_header_accessors_round_trip_env
    req = ActionDispatch::Request.for({ "HTTP_X_EXISTING" => "yes" })
    assert_equal "yes", req.get_header("HTTP_X_EXISTING")
    assert_nil req.get_header("action_dispatch.parameter_filter")

    filter = [ // ].freeze
    assert_equal filter, req.set_header("action_dispatch.parameter_filter", filter)
    assert_equal filter, req.get_header("action_dispatch.parameter_filter")
    assert_equal filter, req.env["action_dispatch.parameter_filter"]

    assert_equal filter, req.delete_header("action_dispatch.parameter_filter")
    assert_nil req.get_header("action_dispatch.parameter_filter")
  end
end
