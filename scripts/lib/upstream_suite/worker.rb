# frozen_string_literal: true

# Boot the emitted tree once, then run each upstream test file in a fork of
# it, so files cannot see each other and the boot is paid for once. A suite
# with no tree loads what it runs against from its own test helper.
# scripts/upstream-suite is the front end and sends the job on stdin.

require "json"
job = JSON.parse($stdin.read)
stage = File.realpath(job["stage"])
replaced = job["replaces"]

require job["runner"] == "rspec" ? "rspec/core" : "minitest"
require File.join(job["tree"], "boot") if job["tree"]
Minitest.seed = 0 if job["runner"] == "minitest"

# The gem under test is installed on most machines, so an unblocked require would test it against itself.
module UpstreamSuiteRequires
  class << self
    attr_accessor :replaced, :stage
    def replaced?(path) = replaced.any? { |name| path == name || path.start_with?("#{name}/") }
    def staged?(path) = $LOAD_PATH.any? { |d| d.start_with?(stage) && File.exist?(File.join(d, "#{path}.rb")) }
  end

  def require(path)
    name = path.to_s
    return false if UpstreamSuiteRequires.replaced?(name) && !UpstreamSuiteRequires.staged?(name)
    super
  end
  private :require
end
UpstreamSuiteRequires.replaced = replaced
UpstreamSuiteRequires.stage = stage
Object.prepend(UpstreamSuiteRequires)

if job["all_failures"] && job["runner"] == "minitest"
  # A test stops at its first failed assertion, which hides every later difference in the same test.
  module UpstreamSuiteSoftAssert
    def assert(test, message = nil)
      super
    rescue Minitest::Assertion => e
      failures << e
      true
    end
  end
  Minitest::Test.prepend(UpstreamSuiteSoftAssert)
end

# Two examples may share a description; the second is "… (2)". A description made of an object's `inspect` has its
# address and path, which no ledger could name.
def upstream_suite_example_name(example, taken)
  name = example.full_description.gsub(/#<(\w+):0x\h+[^>]*>/, '#<\1>')
  return name unless taken.key?(name)
  "#{name} (#{(2..).find { |n| !taken.key?("#{name} (#{n})") }})"
end

def upstream_suite_specs(path)
  status = RSpec::Core::Runner.run(["--options", File::NULL, "--order", "defined", path], $stderr, $stdout)
  results = RSpec.world.all_examples.each_with_object({}) do |example, all|
    result = example.execution_result
    error = result.exception
    messages = error ? ["#{error.class}: #{error.message}\n#{Array(error.backtrace).first(4).join("\n")}"] : []
    all[upstream_suite_example_name(example, all)] = { "status" => result.status == :passed ? "pass" : "fail", "messages" => messages }
  end
  # An error outside every example (a file that does not load, a suite hook) is in no result.
  abort "rspec failed outside its examples" if RSpec.world.non_example_failure
  abort "rspec failed with no failed example" if status != 0 && results.none? { |_, r| r["status"] == "fail" }
  results
end

def upstream_suite_results
  Minitest::Runnable.runnables.each_with_object({}) do |klass, results|
    klass.runnable_methods.each do |name|
      run = klass.new(name).run
      messages = run.failures.map do |f|
        next "#{f.location}: #{f.message}" unless f.is_a?(Minitest::UnexpectedError)
        "#{f.error.class}: #{f.error.message}\n#{f.error.backtrace.first(4).join("\n")}"
      end
      results["#{klass}##{name}"] = { "status" => run.failures.empty? ? "pass" : "fail", "messages" => messages }
    end
  end
end

def upstream_suite_run(stage, file, replaced, runner, result)
  path = File.join(stage, file)
  folders = File.dirname(file).split("/")
  roots = folders.each_index.select { |i| %w[test spec].include?(folders[i]) }.map { |i| File.join(stage, *folders[0..i]) }
  $LOAD_PATH.unshift(File.dirname(path), *roots.reverse)
  if runner == "rspec"
    results = upstream_suite_specs(path)
  else
    load path
    results = upstream_suite_results
  end
  # Not one spelling: Rails' gems drop the underscore of their require path, and view_component keeps it.
  gems = replaced.flat_map { |n| [n, n.delete("_"), n.tr("/", "-")] }.uniq.map { |n| Regexp.escape(n) }.join("|")
  leaked = $LOADED_FEATURES.grep(%r{/gems/(#{gems})-\d+(\.\w+)*(-[^/]+)?/})
  abort "the real gem was loaded:\n#{leaked.first(5).join("\n")}" unless leaked.empty?
  File.write("#{result}.tmp", JSON.generate(results))
  File.rename("#{result}.tmp", result)
end

running = {}
queue = job["files"].each_with_index.to_a
until queue.empty? && running.empty?
  while running.size < job["jobs"] && (file, index = queue.shift)
    slot = File.join(job["out"], index.to_s)
    pid = fork do
      $stdout.reopen("#{slot}.log", "w")
      $stderr.reopen($stdout)
      upstream_suite_run(stage, file, replaced, job["runner"], "#{slot}.json")
      $stdout.flush
      exit!(0)
    end
    running[pid] = [slot, Process.clock_gettime(Process::CLOCK_MONOTONIC) + job["timeout"]]
  end
  running.delete_if do |pid, (slot, deadline)|
    next true if Process.waitpid(pid, Process::WNOHANG)
    next false if Process.clock_gettime(Process::CLOCK_MONOTONIC) < deadline
    Process.kill(:KILL, pid)
    Process.waitpid(pid)
    File.write("#{slot}.log", "timed out after #{job["timeout"]}s\n")
    true
  end
  sleep 0.01
end
