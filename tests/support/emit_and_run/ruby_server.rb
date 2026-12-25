# ruby_server.rb <socket>: runs the harness's scripts in children that start with the emitted app's libraries loaded.
#
# A request is one JSON line (cwd, env, setup, script, out, err). The answer is the child's wait status, or "fresh"
# when the script was not begun and the caller is to start a Ruby of its own: the app did not itself require a library
# loaded here, which this process would hide, or its setup raised.
require "json"
require "socket"

module RoundhouseRubyServer
  # What every emitted app requires as it starts. A name one stops requiring sends all of them to a fresh Ruby.
  PRELOAD = %w[
    rails-html-sanitizer bigdecimal openssl sqlite3 net/http rack/static uri yaml logger json time erb tempfile
    fileutils stringio digest cgi securerandom open3 timeout socket
  ].freeze

  @counts = Hash.new(0)

  class << self
    def serve(path)
      PRELOAD.each { |lib| require lib }
      server = UNIXServer.new(path)
      trap(:TERM) { exit }
      parent = $$
      at_exit { warn "ruby server: #{@counts[:served]} served, #{@counts[:fresh]} left to a fresh ruby" if $$ == parent }
      Process.warmup
      loop { answer(server) }
    end

    # Called by the child's program where the app has booted. The script is begun here, or by a Ruby of its own.
    def begin_script
      @trace.disable
      exit!(1) unless PRELOAD.all? { |lib| @asked[lib] }
      @begun.write("1")
      @begun.close
    end

    private

    def answer(server)
      client = server.accept
      request = JSON.parse(client.gets)
      pipes = { out: IO.pipe, err: IO.pipe, begun: IO.pipe }
      pid = fork do
        trap(:TERM, "DEFAULT")
        server.close
        client.close
        pipes.each_value { |read, _| read.close }
        run(request, pipes.transform_values(&:last))
      end
      # Before the next fork, whose child would hold them open.
      pipes.each_value { |_, write| write.close }
      Thread.new do
        # To the end of each pipe, not of the child: what it started may still write.
        out, err, begun = pipes.values.map { |read, _| Thread.new { read.binmode.read.tap { read.close } } }.map(&:value)
        _, status = Process.wait2(pid)
        @counts[begun.empty? ? :fresh : :served] += 1
        File.binwrite(request["out"], out)
        File.binwrite(request["err"], err)
        client.puts(begun.empty? ? "fresh" : status.to_i)
        client.close
      end
    end

    def run(request, pipes)
      Dir.chdir(request["cwd"])
      $stdin.reopen(File::NULL)
      $stdout.reopen(pipes[:out])
      $stderr.reopen(pipes[:err])
      pipes.values_at(:out, :err).each(&:close)
      ENV.replace(request["env"])
      ARGV.clear
      $0 = "-e"
      @begun = pipes[:begun]
      watch_requires
      # One program, as `ruby -e` reads it: a `BEGIN`, a magic comment or a `return` means what it does there.
      setup = request["setup"].chomp
      program = "#{setup}; RoundhouseRubyServer.begin_script\n#{request["script"]}"
      begin
        RubyVM::InstructionSequence.compile(program, "-e", nil, 1).eval
      rescue Exception => e
        hide_server_frames(e)
        raise
      end
    end

    def watch_requires
      root = "#{Dir.pwd}/"
      @asked = {}
      # Not a method over `require`: the program could see it, in a backtrace and in `method(:require)`.
      @trace = TracePoint.new(:call) do |tp|
        at = caller_locations(2, 1)&.first&.absolute_path
        @asked[tp.binding.local_variable_get(:path).to_s] = true if at&.start_with?(root)
      end
      @trace.enable(target: Kernel.instance_method(:require))
    end

    def hide_server_frames(error)
      while error
        kept = error.backtrace&.reject { |line| line.start_with?(__FILE__) || line.start_with?("<internal:") && line.include?("InstructionSequence") }
        error.set_backtrace(kept.map { |line| line.sub("<compiled>'", "<main>'") }) if kept
        error = error.cause
      end
    end
  end
end

RoundhouseRubyServer.serve(ARGV.shift)
