# Exercise the connection loops and the real cache/lease boundary together.
require_relative "tep_server_harness"
require_relative "../runtime/spinel/request_hooks"
require_relative "../runtime/spinel/tep/thruster_cache"
Tep.send(:remove_const, :APP)
require_relative "../runtime/spinel/tep/app"

EVENTS = []
module Db
  def self.with_connection
    EVENTS << :lease
    yield
    EVENTS << :release
  end
  def self.read_snapshot_begin; end
  def self.read_snapshot_end; end
end

module Sock
  def self.sp_net_close(_fd)
    EVENTS << :close
    0
  end
end

class BodyWire < Wire
  def recv(n)
    EVENTS << :read if recvs > 0
    super
  end
end

module Main
  # Only the two dispatch methods from the scaffold. Stub the session and routes.
  source = File.read(File.expand_path("../runtime/spinel/scaffold/main.rb", __dir__))
  module_eval(source[/^  def self\.dispatch\(req, res\).*?^  def self\.dispatch_app\(req, res\).*?^  end$/m])
  def self.static_asset?(_path) = false
  def self.public_file(_verb, _path) = ""
  def self.restore_session(*) = nil
  def self.persist_session(*) = nil
end

module GemMiddleware
  def self.dispatch(req, res, request)
    EVENTS << [:route, req.verb, req.path, req.raw_body, request.request_id]
    res.headers["Cache-Control"] = "public, max-age=60"
    res.body = "ok"
  end
end

def exchange(server, head, tail = "", buffered: false)
  EVENTS.clear
  Sock.wire = BodyWire.new(head + tail, chunk: buffered ? 4096 : head.bytesize)
  case server
  when "threaded" then Tep::Server::Threaded.handle_connection(7)
  when "scheduled" then Tep::Server::Scheduled.handle_connection(7)
  when "blocking" then Tep::Server.new(Tep::APP).handle_connection(7)
  end
  Sock.wire.out
end

class LaterHook < RequestHooks::Hook
  def admit(view) = 401
  def request_begin(req, res)
    EVENTS << :begin
    res.set_status(403) if req.path == "/early"
    req.req_headers["x-request-id"] << "2" if req.path == "/rewrite"
    req.path == "/early"
  end
  def request_end(req, res) = EVENTS << :end
end

# No admission registration. Even an early answer needs no RequestId loaded.
RequestHooks.register(LaterHook.new)
early = exchange("threaded", "GET /early HTTP/1.1\r\nConnection: close\r\n\r\n")
check("ordinary hook still answers after the lease without request headers",
      early.start_with?("HTTP/1.1 403") && !early.match?(/X-Request-Id|X-Runtime/i) &&
      EVENTS == [:lease, :begin, :end, :release, :close], EVENTS.inspect)

require "securerandom"
require_relative "../runtime/ruby/action_dispatch/request"
require_relative "../runtime/ruby/action_dispatch/request_id"

class FirstHook < RequestHooks::Hook
  def admit(view)
    EVENTS << :first
    raise "unexpected reader" if %i[body raw_body session req_headers request].any? { |m| view.respond_to?(m) }
    view.request_method << "!"
    view.path << "!"
    view.listener_transport << "!"
    view.request_id << "!"
    view.header("X-Request-Id") << "!"
    return 429 if view.path == "/deny"
    return 200 if view.path == "/invalid"
    raise NotImplementedError if view.path == "/error"
    0
  end
end

class SecondHook < RequestHooks::Hook
  def admit(view)
    EVENTS << [view.request_method, view.path, view.listener_transport, view.header("X-REQUEST-ID"), view.request_id]
    view.header("X-Deny") == "yes" ? 403 : 0
  end
  def request_begin(req, res)
    EVENTS << :second_begin
    false
  end
  def request_end(req, res) = EVENTS << :second_end
end
RequestHooks.register(FirstHook.new, admission: true)
RequestHooks.register(SecondHook.new, admission: true)

SERVERS.each_key do |server|
  successor = "GET /next HTTP/1.1\r\nConnection: close\r\n\r\n"
  {"Content-Length: 2" => "ok", "Transfer-Encoding: chunked" => "2\r\nok\r\n0\r\n\r\n"}.each do |framing, body|
    head = "POST /deny HTTP/1.1\r\n#{framing}\r\n\r\n"
    [false, true].each do |buffered|
      out = exchange(server, head, body + successor, buffered: buffered)
      check("#{server} #{framing} buffered=#{buffered} stops on first refusal without reading again",
            EVENTS == [:first, :close] && Sock.wire.recvs == 1 && out.start_with?("HTTP/1.1 429") &&
            out.include?("Connection: close\r\n") && out.end_with?("\r\n\r\n") &&
            !out.match?(/X-Request-Id|X-Runtime|X-Cache/i), [EVENTS, out].inspect)
    end
  end
  {"Content-Length: #{Tep.max_body_bytes + 1}" => 413, "Transfer-Encoding: unknown" => 501,
   "Transfer-Encoding: chunked\r\nContent-Length: 2" => 400}.each do |fields, status|
    out = exchange(server, "POST /deny HTTP/1.1\r\n#{fields}\r\n\r\n")
    check("#{server} framing precedes admission #{status}", out.include?(" #{status} ") && EVENTS == [:close])
  end
  path = "/#{server}"
  head = "GET #{path}?q=1 HTTP/1.1\r\nContent-Length: 2\r\nX-Request-Id: a@!b\r\nConnection: close\r\n"
  seen = [:first, ["GET", path, "tcp", "a@!b", "a@b"]]
  out = exchange(server, head + "\r\n", "ok")
  check("#{server} miss orders admission, body, lease, hooks, route and release",
        out.include?("X-Cache: miss") && out.include?("X-Request-Id: a@b") &&
        EVENTS == seen + [:read, :lease, :begin, :second_begin, [:route, "GET", path, "ok", "a@b"],
                          :second_end, :end, :release, :close], EVENTS.inspect)
  out = exchange(server, head.sub("a@!b", "hit") + "\r\n", "ok")
  check("#{server} hit still admits and reads but skips lease and later hooks",
        out.include?("X-Cache: hit") && out.include?("X-Request-Id: a@b") &&
        EVENTS == [:first, ["GET", path, "tcp", "hit", "hit"], :read, :close], EVENTS.inspect)
  out = exchange(server, head + "X-Deny: yes\r\n\r\n", "ok")
  check("#{server} admission can refuse a cached path", out.include?(" 403 ") && EVENTS == seen + [:close])
end

[nil, "", "!!!"].each do |raw|
  field = raw.nil? ? "" : "X-Request-Id: #{raw}\r\n"
  out = exchange("threaded", "POST /id HTTP/1.1\r\n#{field}Connection: close\r\n\r\n")
  id = out[/^X-Request-Id: ([^\r]*)\r$/, 1]
  check("admission ID reaches dispatch and response for #{raw.inspect}",
        (raw == "!!!" ? id == "" : id.to_s.match?(/\A\h{8}-\h{4}-\h{4}-\h{4}-\h{12}\z/)) &&
        EVENTS[1].last == id && EVENTS.include?([:route, "POST", "/id", "", id]), EVENTS.inspect)
end

%w[invalid error].each do |path|
  out = exchange("threaded", "GET /#{path} HTTP/1.1\r\n\r\n")
  check("#{path} closes with 500", out.start_with?("HTTP/1.1 500") && EVENTS == [:first, :close])
end
out = exchange("threaded", "GET /rewrite HTTP/1.1\r\nX-Request-Id: a!\r\nConnection: close\r\n\r\n")
check("a later edit to the input still takes effect", out.include?("X-Request-Id: a2\r\n"))
abort "admission checks failed" unless CHECKS.all?
puts "done"
