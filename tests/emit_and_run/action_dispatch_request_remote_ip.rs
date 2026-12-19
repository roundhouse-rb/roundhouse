use super::emit_and_run;

#[test]
fn overlay_request_remote_ip_and_forwarded_host_parity() {
    let run = emit_and_run::real_blog().run_ruby(
        r##"def check(expected, actual, label)
  raise "#{label}: expected #{expected.inspect}, got #{actual.inspect}" unless expected == actual
end

# Invalid X-Forwarded-For entries are skipped without poisoning fallback or return.
check("198.51.100.7", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => "198.51.100.7, unknown",
).remote_ip, "xff trailing unknown")

check("127.0.0.1", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => "unknown",
).remote_ip, "xff only unknown")

check("10.1.2.3", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => "unknown, 10.1.2.3",
).remote_ip, "xff leading unknown + trusted")

# Link-local ranges match Rails 8.1.4.1 TRUSTED_PROXIES; CGNAT stays untrusted for remote_ip.
check("198.51.100.7", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => "198.51.100.7, 169.254.1.2",
).remote_ip, "xff link-local v4")

check("198.51.100.7", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => "198.51.100.7, fe80::1",
).remote_ip, "xff link-local v6")

check("100.64.0.1", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "100.64.0.1",
  "HTTP_X_FORWARDED_FOR" => "198.51.100.7",
).remote_ip, "remote_ip cgnat untrusted")

# Forwarded-host preserves existing link-local and CGNAT policy.
%w[169.254.1.2 fe80::1 100.64.0.1 ::ffff:100.64.0.1].each do |peer|
  req = ActionDispatch::Request.new(
    "REMOTE_ADDR" => peer,
    "HTTP_HOST" => "upstream.test",
    "HTTP_X_FORWARDED_HOST" => "public.test",
  )
  check("public.test", req.host, "forwarded_host trusted #{peer}")
end

%w[203.0.113.5 100.63.255.255 100.128.0.1 fec0::1].each do |peer|
  req = ActionDispatch::Request.new(
    "REMOTE_ADDR" => peer,
    "HTTP_HOST" => "upstream.test",
    "HTTP_X_FORWARDED_HOST" => "public.test",
  )
  check("upstream.test", req.host, "forwarded_host untrusted #{peer}")
end

# Scoped link-local IPv6 peers, port validation, and invalid UTF-8 XFF entries.
scoped = ActionDispatch::Request.new(
  "REMOTE_ADDR" => "fe80::1%eth0",
  "HTTP_HOST" => "upstream.test",
  "HTTP_X_FORWARDED_HOST" => "public.test",
  "HTTP_X_FORWARDED_FOR" => "198.51.100.7, 192.0.2.8:bad-port, [2001:db8::42]junk",
)
check("public.test", scoped.host, "forwarded_host scoped fe80::1%eth0")
check("198.51.100.7", scoped.remote_ip, "xff skips malformed ports and bracket junk")

bad_utf8 = (+"198.51.100.7, \xFF, 10.0.0.4").force_encoding("UTF-8")
check("198.51.100.7", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => bad_utf8,
).remote_ip, "xff skips invalid utf-8 entry without raising")

check("127.0.0.1", ActionDispatch::Request.new(
  "REMOTE_ADDR" => "127.0.0.1",
  "HTTP_X_FORWARDED_FOR" => (+"\xFF").force_encoding("UTF-8"),
).remote_ip, "xff only invalid utf-8 falls back to peer")

puts "overlay ActionDispatch::Request remote_ip passed"
"##,
    );
    run.assert_passes();
    assert!(
        run.stdout
            .contains("overlay ActionDispatch::Request remote_ip passed")
    );
}
