# frozen_string_literal: true
# Test support the CRuby tree can give and the spinel tree cannot:
# loaded last by test/test_helper.rb on the ruby target only
# (`project.rs::apply_cruby_test_support`).
#
# Rails' `ActiveSupport::Testing::ConstantStubbing#stub_const`, as Rails
# writes it: the constant is REPLACED for the block and put back after,
# so code that reads it at call time (`Message::Pagination::PAGE_SIZE`,
# `Opengraph::Fetch::TIMEOUT`) sees the stub. Most sites never reach
# this: `lower::stub_const` rewrites them to a value stack every target
# shares. What is left is a stub that changes the constant's type, or
# one read reflectively (`const_get`) — here the real helper answers
# them; the spinel harness's fails the test saying why.
class TestBase
  def stub_const(mod, constant, new_value)
    old_value = mod.const_get(constant, false)
    begin
      mod.send(:remove_const, constant)
      mod.const_set(constant, new_value)
      yield
    ensure
      mod.send(:remove_const, constant) if mod.const_defined?(constant, false)
      mod.const_set(constant, old_value)
    end
  end
end

# Rails-dom-testing's `css_select`: the elements of the last response
# matching `selector`, as Nokogiri nodes (`node["id"]`). Rails' own is
# Nokogiri; the shared harness's `Dom` is a scanner that matches a
# selector's LAST compound and keeps no per-element attributes, so a
# descendant selector read from it would answer for the whole page.
# A spinel tree that carries spinel-nokogiri gets the same helper
# (`project::SPINEL_CSS_SELECT`).
require "nokogiri"

# rails-dom-testing parses with HTML5 where Nokogiri has the parser and
# HTML4 where it does not, which is JRuby.
HTML_FRAGMENT_PARSER = defined?(Nokogiri::HTML5) ? Nokogiri::HTML5 : Nokogiri::HTML4

class TestBase
  def css_select(selector)
    HTML_FRAGMENT_PARSER.fragment(@__response.body.to_s).css(selector).to_a
  end
end

# ActionCable::TestHelper#assert_broadcast_on: some broadcast to
# `stream` — during the block, or so far in this test without one —
# carries `data`, compared as Rails compares it, after a JSON round
# trip (symbol keys and all become what the wire carries).
module ActionCable
  module TestHelper
    def assert_broadcast_on(stream, data, &block)
      entries =
        if block
          capture_broadcasts_on(stream, &block)
        else
          Broadcasts.log.select { |entry| entry[:stream] == stream }
        end
      # The CRuby tree logs the Hash it publishes; the shared harness's
      # version, which this replaces, reads the spinel tree's JSON text.
      # Both compare after the same round trip.
      wire = ->(value) { ::JSON.parse(value.is_a?(String) ? value : ::JSON.generate(value)) }
      want = wire.(data)
      payloads = entries.map { |entry| entry[:payload] }.compact
      return if payloads.any? { |payload| wire.(payload) == want }
      raise "assert_broadcast_on failed: no broadcast to #{stream.inspect} carried #{want.inspect}; " \
            "got #{payloads.inspect}"
    end
  end
end

# Cache events go through `ActiveSupport::Notifications` in
# runtime/ruby/active_support_notifications.rb. This overlay used to
# keep a second subscriber list; the store below only publishes.

# ActiveSupport's own store reports what Rails' does: `cache_read` with
# the normalized key and `hit`, `cache_write`, and `cache_read_multi`
# with the keys asked for and the ones found (`hits`) — the events
# campfire's fragment tests subscribe to. A fetch is a read, then on a
# miss a write, as Rails instruments it.
module ActiveSupport
  module Cache
    class MemoryStore
      module Instrumented
        def read(name, options = nil)
          key = ActiveSupport::Cache.expanded_key(name)
          hit = exist?(name)
          value = super
          ActiveSupport::Notifications.instrument("cache_read.active_support", { key: key, hit: hit })
          value
        end

        def write(name, value, options = nil)
          stored = super
          ActiveSupport::Notifications.instrument("cache_write.active_support", { key: ActiveSupport::Cache.expanded_key(name) })
          stored
        end

        def fetch(name)
          key = ActiveSupport::Cache.expanded_key(name)
          hit = exist?(name)
          ActiveSupport::Notifications.instrument("cache_read.active_support", { key: key, hit: hit, super_operation: :fetch })
          super
        end

        def read_multi(*names)
          found = super
          ActiveSupport::Notifications.instrument("cache_read_multi.active_support", {
            key: names.map { |name| ActiveSupport::Cache.expanded_key(name) },
            hits: found.keys.map { |name| ActiveSupport::Cache.expanded_key(name) }
          })
          found
        end
      end
      prepend Instrumented
    end
  end
end

# Rails' collection renderer reports `render_collection.action_view`
# once per collection: the partial's template file, the element count,
# and — under collection caching — how many fragments were served from
# the store. The runtime's hook carries the facts; this reports them.
module ActionView
  module ViewHelpers
    class << self
      alias_method :__rh_collection_rendered, :collection_rendered

      def collection_rendered(identifier, hits)
        ActiveSupport::Notifications.instrument("render_collection.action_view", {
          identifier: File.join(Dir.pwd, identifier),
          count: hits.length,
          cache_hits: hits.count { |hit| !hit.nil? }
        })
        __rh_collection_rendered(identifier, hits)
      end
    end
  end
end

# The integration session's cookie jar is Rack::Test's, which answers nil
# for a cookie the browser never held — `assert_not cookies[
# "_campfire_session"]` asks exactly that — and "" for one a response
# deleted, as it keeps the expired entry (Rails 8's generated
# `assert_empty cookies[:session_id]` after sign-out reads it). The
# shared harness drops a deleted cookie (`accept_cookies`), so the names
# it dropped are remembered here; the runtime's controller-side jar
# answers "" for both (typed String, see action_controller/cookies.rb).
# The names live on the test, not the jar: the harness builds a fresh jar
# from each response's accepted cookies.
module TestCookieReads
  attr_writer :deleted_cookie_names

  def [](key)
    name = key.to_s
    return super if to_h.key?(name)
    (@deleted_cookie_names || []).include?(name) ? "" : nil
  end
end

module RequestDispatch
  module NilCookieReads
    def cookies
      jar = super
      jar.extend(TestCookieReads) unless jar.is_a?(TestCookieReads)
      jar.deleted_cookie_names = deleted_cookie_names
      jar
    end

    def deleted_cookie_names
      @__deleted_cookie_names ||= []
    end

    def accept_cookies(carried, pending)
      names = deleted_cookie_names
      pending.each do |k, v|
        if v == ""
          names << k unless names.include?(k)
        else
          names.delete(k)
        end
      end
      super
    end
  end
  prepend NilCookieReads
end

# rails-dom-testing's `assert_select` hands its block the matched
# elements; the shared harness's string scanner has no elements to
# hand. Here they are Nokogiri's, selected from the same root.
module RequestDispatch
  module SelectedElements
    def assert_select(selector_or_root, content_or_opts = nil, opts = nil, &block)
      return super unless block
      super(selector_or_root, content_or_opts, opts, &nil)
      if selector_or_root.is_a?(String)
        root = HTML_FRAGMENT_PARSER.fragment(@__response.body.to_s)
        selector = selector_or_root
        substitute = content_or_opts
      else
        root = selector_or_root
        root = HTML_FRAGMENT_PARSER.fragment(root.to_s) if root.is_a?(String)
        selector = content_or_opts
        substitute = opts
      end
      if selector.include?("?") && (substitute.is_a?(String) || substitute.is_a?(Numeric))
        selector = selector.sub("?", substitute.to_s.inspect)
      end
      block.call(root.css(selector))
    end
  end
  prepend SelectedElements
end

module Rails
  class MemoryStore
    module Instrumented
      def read_str(key)
        value = super
        ActiveSupport::Notifications.instrument("cache_read.active_support", { key: key.to_s, hit: !value.nil? })
        value
      end

      def write_str(key, value, ttl)
        stored = super
        ActiveSupport::Notifications.instrument("cache_write.active_support", { key: key.to_s })
        stored
      end
    end
    prepend Instrumented
  end
end

# Rails' own ActiveSupport::Testing::TimeHelpers, in place of the shared
# harness's offset stand-in: `travel_to` / `travel` / `freeze_time` stub
# `Time.now`, `Time.new`, `Date.today` and `DateTime.now`, so app and
# test code reading any of them — `Time.current`, which the lowering
# grounds to `Time.now.utc`, included — sees the traveled instant, held
# still as Rails holds it. `ActiveSupport.now` (every stamped
# `created_at`) reads `Time.now`, so it moves with them. The stand-in
# moved only `ActiveSupport.now` and `Time.now`, so `Date.today` inside
# `travel_to` answered the real date.
require_relative "../runtime/active_support_testing_time_helpers"

# Minitest's `after_teardown`, where TimeHelpers travels back: the
# emitted driver calls only `__t.teardown`, the test class's own, which
# need not call super. Prepended to each test class, this runs the hook
# once that teardown returns or raises, so a stub cannot outlive its
# test into the next one's fixture reset (which runs before `setup`).
module RoundhouseAfterTeardown
  def teardown
    super
  ensure
    ActiveJob::PERFORMED_CRUBY.clear if defined?(ActiveJob::PERFORMED_CRUBY)
    after_teardown
  end
end

# CRuby `ActiveJob::TestHelper#enqueued_jobs` / `#performed_jobs` /
# `#clear_performed_jobs`: exposes each held job with both symbol keys
# (`:job`, `:args`, `:at` — Rails' TestAdapter) and string keys
# (`"job_class"`, `"arguments"`, `"at"` — serialized job hash shape),
# extracting the arguments captured in the held lambda's binding.
module ActiveJob
  PERFORMED_CRUBY = []

  class << self
    def __rh_cruby_job_entry(name, at, work)
      klass = begin
        Object.const_get(name)
      rescue NameError
        name
      end
      args = __rh_extract_held_args(klass, work)
      scheduled = at && at > 0.0 ? at : nil
      {
        job: klass,
        "job_class" => name,
        args: args,
        "arguments" => args,
        at: scheduled,
        "at" => scheduled
      }
    end

    def __rh_extract_held_args(klass, work)
      return [] unless work.respond_to?(:binding)
      b = work.binding
      if klass.is_a?(Class) && klass.respond_to?(:perform_later)
        pos = []
        kwargs = {}
        klass.method(:perform_later).parameters.each do |kind, pname|
          next unless pname && b.local_variable_defined?(pname)
          case kind
          when :req, :opt
            pos << b.local_variable_get(pname)
          when :rest
            pos.concat(Array(b.local_variable_get(pname)))
          when :keyreq, :key
            kwargs[pname] = b.local_variable_get(pname)
          when :keyrest
            extra = b.local_variable_get(pname)
            kwargs.merge!(extra) if extra.is_a?(Hash)
          end
        end
        pos << kwargs unless kwargs.empty?
        pos
      else
        b.local_variables.map { |pname| b.local_variable_get(pname) }
      end
    rescue StandardError
      []
    end

    alias_method :__rh_shared_perform_held, :perform_held

    def perform_held(only)
      ran = 0
      i = 0
      limit = HELD.length
      while i < limit && i < HELD.length
        if only.empty? || only.include?(HELD_NAMES[i])
          name = HELD_NAMES[i]
          at = HELD_AT[i]
          work = HELD[i]
          entry = __rh_cruby_job_entry(name, at, work)
          HELD.delete_at(i)
          HELD_NAMES.delete_at(i)
          HELD_AT.delete_at(i)
          limit -= 1
          work.call
          PERFORMED_CRUBY << entry
          ran += 1
        else
          i += 1
        end
      end
      ran
    end
  end

  module TestHelper
    def enqueued_jobs
      entries = []
      i = 0
      while i < ActiveJob::HELD_NAMES.length
        entries << ActiveJob.__rh_cruby_job_entry(
          ActiveJob::HELD_NAMES[i],
          ActiveJob::HELD_AT[i],
          ActiveJob::HELD[i]
        )
        i += 1
      end
      entries
    end

    def performed_jobs
      ActiveJob::PERFORMED_CRUBY.dup
    end

    def clear_performed_jobs
      ActiveJob::PERFORMED_CRUBY.clear
      nil
    end
  end
end

class TestBase
  remove_method :travel_to, :travel, :travel_back, :freeze_time
  include ActiveSupport::Testing::TimeHelpers

  def self.inherited(subclass)
    super
    subclass.prepend(RoundhouseAfterTeardown)
  end
end
