# frozen_string_literal: true
begin
  require "rack"
rescue LoadError
  nil
end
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

# Nokogiri-backed `css_select` and `assert_select` / `assert_dom` matching
# rails-dom-testing: full CSS selectors (descendants, combinators, attribute
# operators, `:not(...)`, `:match`), unquoted `?` substitutions, `text:` /
# `html:` whitespace-normalized filtering before `count:` / `minimum:` /
# `maximum:`, nested block scoping, and `@html_document` reuse.
module RoundhouseSelectorAssertions
  NO_STRIP = %w[pre script style textarea].freeze

  class SubstitutionContext
    def substitute!(selector, values)
      out = +""
      i = 0
      n = selector.length
      quote = nil
      while i < n
        ch = selector[i]
        if quote
          out << ch
          if ch == "\\" && i + 1 < n
            i += 1
            out << selector[i]
          elsif ch == quote
            quote = nil
          end
        elsif ch == "'" || ch == '"'
          quote = ch
          out << ch
        elsif ch == "?" && !values.empty? && substitutable?(values.first)
          val = values.shift
          out << val.to_s.inspect
        else
          out << ch
        end
        i += 1
      end
      out
    end

    def match(matches, attribute, matcher)
      re = Regexp.new(matcher)
      matches.find_all { |node| node[attribute] =~ re }
    end

    private

    def substitutable?(value)
      value.is_a?(Symbol) || value.is_a?(Numeric) || value.is_a?(String) || value.is_a?(Regexp)
    end
  end

  def _parse_select_html(html)
    str = html.to_s
    if str.match?(/\A\s*(?:<!doctype\b|<html\b)/i)
      HTML_FRAGMENT_PARSER.parse(str)
    else
      HTML_FRAGMENT_PARSER.fragment(str)
    end
  end

  def document_root_element
    if defined?(@html_document) && !@html_document.nil?
      doc = @html_document
      return doc.respond_to?(:root) && doc.root ? doc.root : doc
    end
    body = if defined?(@__response) && !@__response.nil?
      @__response.body.to_s
    elsif defined?(@rendered) && !@rendered.nil?
      @rendered.to_s
    else
      ""
    end
    @html_document = _parse_select_html(body)
    @html_document.respond_to?(:root) && @html_document.root ? @html_document.root : @html_document
  end

  def _select_nodeset(node)
    case node
    when Nokogiri::XML::NodeSet, Nokogiri::XML::DocumentFragment
      node
    when Nokogiri::XML::Document
      node.root ? Nokogiri::XML::NodeSet.new(node, [node.root]) : node
    when Nokogiri::XML::Node
      Nokogiri::XML::NodeSet.new(node.document, [node])
    when Array
      first = node.first
      if first.is_a?(Nokogiri::XML::Node)
        Nokogiri::XML::NodeSet.new(first.document, node)
      else
        _parse_select_html(node.map(&:to_s).join)
      end
    else
      _parse_select_html(node.to_s)
    end
  end

  def css_select(*args)
    raise ArgumentError, "you at least need a selector argument" if args.empty?
    values = args.dup
    root = values.first.is_a?(String) ? document_root_element : values.shift
    selector = values.shift.to_s
    ctx = SubstitutionContext.new
    selector = ctx.substitute!(selector, values)
    _select_nodeset(root).css(selector, ctx)
  end

  def assert_select(*args, &block)
    raise ArgumentError, "you at least need a selector argument" if args.empty?
    values = args.dup
    if values.first.nil?
      raise ArgumentError, "First argument is either selector or element to select, but nil found."
    end
    root = values.first.is_a?(String) ? (@__select_root || document_root_element) : values.shift
    selector_arg = values.shift
    raise ArgumentError, "Expecting a selector as the first argument" unless selector_arg.is_a?(String)

    ctx = SubstitutionContext.new
    selector = ctx.substitute!(selector_arg, values)

    tests = {}
    comparator = values.shift
    case comparator
    when Hash
      tests = comparator.dup
    when String, Regexp
      tests[:text] = comparator
    when Integer
      tests[:count] = comparator
    when Range
      tests[:minimum] = comparator.begin
      tests[:maximum] = comparator.end
    when FalseClass
      tests[:count] = 0
    when NilClass, TrueClass
      tests[:minimum] = 1
    else
      raise ArgumentError, "I don't understand what you're trying to match: #{comparator.inspect}"
    end
    if values.first.is_a?(Hash) && !comparator.is_a?(Hash)
      tests = tests.merge(values.shift)
    end
    message = values.shift

    if tests.key?(:count) && !tests[:count].nil?
      tests[:minimum] = tests[:maximum] = tests[:count]
    else
      tests[:minimum] ||= 1
    end

    matches = _select_nodeset(root).css(selector, ctx)
    match_with = tests[:text] || tests[:html]
    if match_with && !matches.empty?
      text_matches = tests.key?(:text)
      html_matches = tests.key?(:html)
      regex_matching = match_with.is_a?(Regexp)
      remaining = matches.reject do |node|
        content = text_matches ? node.text.dup : node.inner_html.dup
        unless NO_STRIP.include?(node.name)
          content.strip!
          content.gsub!(/\s+/, " ") unless html_matches
        end
        content.delete_prefix!("\n") if text_matches && node.name == "textarea"
        next if regex_matching ? (content =~ match_with) : (content == match_with)
        true
      end
      matches = Nokogiri::XML::NodeSet.new(matches.document, remaining)
    end

    count = matches.size
    if tests[:minimum] && count < tests[:minimum]
      detail = message ? "#{message}. " : ""
      raise "#{detail}expected at least #{tests[:minimum]} element(s) matching #{selector.inspect}" \
            "#{match_with ? " with #{match_with.inspect}" : ""}, found #{count}"
    end
    if tests[:maximum] && count > tests[:maximum]
      detail = message ? "#{message}. " : ""
      raise "#{detail}expected at most #{tests[:maximum]} element(s) matching #{selector.inspect}" \
            "#{match_with ? " with #{match_with.inspect}" : ""}, found #{count}"
    end

    if block
      prev = @__select_root
      @__select_root = matches
      begin
        yield matches
      ensure
        @__select_root = prev
      end
    end
    matches
  end
  alias_method :assert_dom, :assert_select
end

class TestBase
  include RoundhouseSelectorAssertions
end

# turbo-rails' module of the Turbo stream assertions, which every test case has here: a test class may be named under it.
module Turbo
  module Broadcastable
    module TestHelper
    end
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
      wire = lambda do |value|
        [:json, ::JSON.parse(value.is_a?(String) ? value : ::JSON.generate(value))]
      rescue ::JSON::ParserError
        # Not JSON: a Turbo stream goes out as its markup, which is no JSON String of the same text.
        [:text, value]
      end
      want = wire.(data)
      # A Turbo action is logged as its parts, not as a payload.
      payloads = entries.map do |entry|
        next entry[:payload] if entry[:action] == :message
        Broadcasts.render_fragment(action: entry[:action], target: entry[:target], html: entry[:html], attributes: entry[:attributes].to_s)
      end.compact
      return if payloads.any? { |payload| wire.(payload) == want }
      raise "assert_broadcast_on failed: no broadcast to #{stream.inspect} carried #{want.last.inspect}; " \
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

# CRuby selector assertions and `process_action.action_controller`
# instrumentation on every request dispatched through `RequestDispatch`.
module RequestDispatch
  prepend RoundhouseSelectorAssertions

  module CrubyControllerInstrumentation
    def _rh_log_request_start(controller)
      return unless defined?(Rails) && Rails.respond_to?(:logger)
      logger = Rails.logger
      return unless logger && logger.respond_to?(:info)
      return if logger.respond_to?(:info?) && !logger.info?
      req = controller.respond_to?(:request) ? controller.request : nil
      return unless req
      filters = if Rails.respond_to?(:application) && Rails.application
        if Rails.application.respond_to?(:config) && Rails.application.config.respond_to?(:filter_parameters)
          Rails.application.config.filter_parameters
        elsif Rails.application.respond_to?(:config_filter_parameters)
          Rails.application.config_filter_parameters
        else
          []
        end
      else
        []
      end
      parameter_filter = defined?(ActiveSupport::ParameterFilter) ? ActiveSupport::ParameterFilter.new(filters) : nil
      verb = req.respond_to?(:request_method) ? req.request_method : "GET"
      path_only = req.respond_to?(:path) ? req.path.to_s : "/"
      qs = req.respond_to?(:query_string) ? req.query_string.to_s : ""
      fullpath = if qs.empty? || parameter_filter.nil?
        qs.empty? ? path_only : "#{path_only}?#{qs}"
      else
        filtered_qs = qs.split("&", -1).map do |pair|
          if pair.include?("=")
            raw_k, raw_v = pair.split("=", 2)
            dec_k = (URI.decode_www_form_component(raw_k) rescue raw_k)
            dec_v = (URI.decode_www_form_component(raw_v) rescue raw_v)
            filter_k = dec_k.include?("[") ? dec_k.tr("[]", ".").squeeze(".").chomp(".") : dec_k
            fv = parameter_filter.filter_param(filter_k, dec_v)
            fv == dec_v ? pair : "#{raw_k}=#{fv}"
          else
            pair
          end
        end.join("&")
        "#{path_only}?#{filtered_qs}"
      end
      logger.info(%(Started #{verb} "#{fullpath}"))
      raw_params = if controller.respond_to?(:params) && controller.params && !controller.params.is_a?(RoundhouseBadJsonParams)
        p = controller.params
        p.respond_to?(:to_unsafe_h) ? p.to_unsafe_h : (p.is_a?(Hash) ? p : nil)
      end
      if raw_params && !raw_params.empty?
        filtered = parameter_filter ? parameter_filter.filter(raw_params) : raw_params
        logger.info("  Parameters: #{filtered.inspect}")
      end
    rescue StandardError
      nil
    end

    def dispatch_controller_action(controller, action)
      @html_document = nil
      @__select_root = nil
      prev_executor_depth = Thread.current[:__rh_executor_depth] || 0
      Thread.current[:__rh_executor_depth] = prev_executor_depth + 1
      run_dispatch = lambda do
        _rh_log_request_start(controller)
        if ActiveSupport::Notifications.process_listening?
          processing = ActiveSupport::Notifications.start_processing(controller.class.name, action.to_s)
          action_exception = nil
          begin
            super
          rescue Exception => ex
            action_exception = ex
            raise
          ensure
            ActiveSupport::Notifications.process_action(controller.class.name, action.to_s, processing, controller, action_exception) unless processing == 0.0
          end
        else
          super
        end
      end
      begin
        if defined?(Rails) && Rails.respond_to?(:application) && Rails.application && Rails.application.respond_to?(:executor)
          Rails.application.executor.wrap(&run_dispatch)
        else
          run_dispatch.call
        end
      ensure
        # Not where the app's own `handle_unverified_request` rendered over it.
        refusal = controller.instance_variable_get(:@_forgery_refusal)
        @__answered_error = true if refusal && controller.status.to_i == 422 && controller.__rh_response_body == refusal
        Thread.current[:__rh_executor_depth] = prev_executor_depth
        ActiveSupport.reset_current_attributes! if prev_executor_depth == 0
      end
    end
  end
  prepend CrubyControllerInstrumentation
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

      def read_multi(*names)
        found = super
        ActiveSupport::Notifications.instrument("cache_read_multi.active_support", {
          key: names.map(&:to_s),
          hits: found.keys.map(&:to_s)
        })
        found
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
module Minitest
  class Assertion < RuntimeError; end unless const_defined?(:Assertion)
end

class TestBase
  def before_setup
    nil
  end unless method_defined?(:before_setup)
end

module RoundhouseAfterTeardown
  def setup
    ActiveSupport.reset_current_attributes!
    before_setup if respond_to?(:before_setup)
    super
  end

  def teardown
    super
  ensure
    ActiveJob::PERFORMED_CRUBY.clear if defined?(ActiveJob::PERFORMED_CRUBY)
    @html_document = nil
    @__select_root = nil
    ActiveJob::PERFORMED_CRUBY.clear if defined?(ActiveJob::PERFORMED_CRUBY)
    ActiveSupport.reset_current_attributes!
    Db.reset_routed_pools! if defined?(Db) && Db.respond_to?(:reset_routed_pools!)
    after_teardown
  end

  def assert_raises(*expected, &block)
    raise ArgumentError, "assert_raises requires a block" unless block
    msg = expected.last.is_a?(String) ? expected.pop : nil
    expected = [StandardError] if expected.empty?
    begin
      yield
    rescue Exception => e
      if expected.any? { |k| k.is_a?(Module) && e.is_a?(k) }
        return e unless e.is_a?(Minitest::Assertion) && expected.none? { |k| k == Minitest::Assertion || k == RuntimeError }
      end
      if e.is_a?(StandardError) && !e.is_a?(Minitest::Assertion)
        prefix = msg ? "#{msg}.\n" : ""
        raise Minitest::Assertion, "#{prefix}#{expected.join(', ')} expected, but got #{e.class}: #{e.message}"
      end
      raise
    end
    raise Minitest::Assertion, (msg || "expected #{expected.join(', ')} to be raised, but nothing was raised")
  end
  alias assert_raise assert_raises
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
      meta = defined?(ActiveJob::HELD_SERIALIZED) ? ActiveJob::HELD_SERIALIZED[work.object_id] : nil
      args = if meta && meta.key?("_rh_raw_args")
        raw_a = meta["_rh_raw_args"] || []
        raw_kw = meta["_rh_raw_kwargs"] || {}
        raw_kw.empty? ? raw_a.dup : (raw_a + [raw_kw])
      else
        __rh_extract_held_args(klass, work)
      end
      scheduled = at && at > 0.0 ? at : nil
      entry = {
        job: klass,
        "job_class" => name,
        args: args,
        "arguments" => args,
        at: scheduled,
        "at" => scheduled
      }
      if meta.is_a?(Hash)
        meta.each do |k, v|
          next if k == "_rh_raw_args" || k == "_rh_raw_kwargs"
          next if k == "job_class" || k == "arguments" || k == "at"
          entry[k] = v
        end
      end
      entry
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
      @__rh_in_perform_held = true
      begin
        while i < limit && i < HELD.length
          if only.empty? || only.include?(HELD_NAMES[i])
            name = HELD_NAMES[i]
            at = HELD_AT[i]
            work = HELD[i]
            entry = __rh_cruby_job_entry(name, at, work)
            ActiveJob::HELD_SERIALIZED.delete(work.object_id) if defined?(ActiveJob::HELD_SERIALIZED)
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
      ensure
        @__rh_in_perform_held = false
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

    def assert_performed_jobs(count, only: [], except: [], &block)
      only_names = Array(only).map { |j| j.is_a?(Module) ? j.name.to_s : j.to_s }
      except_names = Array(except).map { |j| j.is_a?(Module) ? j.name.to_s : j.to_s }
      before = 0
      if block
        before = ActiveJob::PERFORMED_CRUBY.length
        perform_enqueued_jobs(only: only_names, &block)
      end
      slice = ActiveJob::PERFORMED_CRUBY[before..] || []
      matching = slice.select do |entry|
        cls = entry["job_class"] || (entry[:job].is_a?(Module) ? entry[:job].name : entry[:job])
        cls_name = cls.to_s
        (only_names.empty? || only_names.include?(cls_name)) && !except_names.include?(cls_name)
      end
      actual = matching.length
      return if actual == count
      raise(Minitest::Assertion,
            "assert_performed_jobs failed: expected #{count} " \
            "job(s)#{only_names.empty? ? "" : " of #{only_names.join(", ")}"}, got #{actual}")
    end

    def assert_no_performed_jobs(only: [], except: [], &block)
      assert_performed_jobs(0, only: only, except: except, &block)
    end
  end
end

class TestBase
  # CRuby Nokogiri-backed `TurboStreamElement` so `capture_turbo_stream_broadcasts`
  # entries answer `at_css`, `css`, `text`, `inner_html`, `to_html`, and attribute
  # reads on `<template>` payloads and extra `<turbo-stream>` attributes (such as
  # `targets="..."` and `request-id="..."`) just like turbo-rails.
  class TurboStreamElement
    def initialize(action, target, html = "", node = nil, attributes: "")
      @action = action
      @target = target
      @html = html.to_s
      @node = node
      @attributes = attributes.to_s
    end

    def self.scan(html, into)
      Nokogiri::HTML::DocumentFragment.parse(html.to_s).css("turbo-stream").each do |el|
        into << new(el["action"], el["target"], "", el)
      end
      into
    end

    def [](name)
      key = name.to_s
      return @node[key] if @node
      case key
      when "action" then @action
      when "target" then @target
      else
        dom_node[key]
      end
    end

    def at_css(*args)
      dom_node.at_css(*args)
    end

    def css(*args)
      dom_node.css(*args)
    end

    def text
      dom_node.text
    end

    def inner_html
      dom_node.inner_html
    end

    def to_html
      dom_node.to_html
    end

    def to_s
      to_html
    end

    def children
      dom_node.children
    end

    private

    def dom_node
      @node ||= begin
        markup = if defined?(Broadcasts) && Broadcasts.respond_to?(:render_fragment)
          Broadcasts.render_fragment(action: @action.to_s.to_sym, target: @target.to_s, html: @html, attributes: @attributes)
        else
          target_attr = @target.nil? || @target.to_s.empty? ? "" : %( target="#{CGI.escapeHTML(@target.to_s)}")
          body = @action.to_s == "refresh" || @action.to_s == "remove" ? "" : "<template>#{@html}</template>"
          %(<turbo-stream#{@attributes} action="#{CGI.escapeHTML(@action.to_s)}"#{target_attr}>#{body}</turbo-stream>)
        end
        Nokogiri::HTML::DocumentFragment.parse(markup).at_css("turbo-stream")
      end
    end
  end

  def capture_turbo_stream_broadcasts(streamables, &block)
    from = block && Rails.application.config_turbo_broadcast_delta ? Broadcasts.log.length : 0
    block.call if block
    stream = turbo_stream_name(streamables)
    elements = []
    log = Broadcasts.log
    from = 0 if from > log.length
    i = from
    while i < log.length
      entry = log[i]
      i += 1
      next unless entry[:stream] == stream
      if entry[:action] == :message
        payload = entry[:payload].to_s
        html = payload.start_with?("\"") ? JSON.parse(payload).to_s : payload
        TurboStreamElement.scan(html, elements)
      else
        action = entry[:action].to_s
        target = action == "refresh" || (entry[:target].to_s.empty? && entry[:attributes].to_s.include?("targets=")) ? nil : entry[:target].to_s
        elements << TurboStreamElement.new(action, target, entry[:html].to_s, nil, attributes: entry[:attributes].to_s)
      end
    end
    elements
  end

  remove_method :travel_to, :travel, :travel_back, :freeze_time
  include ActiveSupport::Testing::TimeHelpers

  # Rails' `assert_difference` / `assert_no_difference` supporting Hash
  # (`{ -> { A.count } => 1, -> { B.count } => -1 }`), Array (`[-> { ... }]`),
  # and single-callable forms.
  def assert_difference(expression, *rest, &block)
    if expression.is_a?(Hash)
      message = rest.first
      pairs = expression.map { |expr, diff| [expr, diff] }
    elsif expression.is_a?(Array)
      diff = rest.empty? ? 1 : rest[0]
      message = rest[1]
      pairs = expression.map { |expr| [expr, diff] }
    else
      diff = rest.empty? ? 1 : rest[0]
      message = rest[1]
      pairs = [[expression, diff]]
    end
    befores = pairs.map { |expr, _| expr.call }
    result = block.call
    pairs.each_with_index do |(expr, expected), idx|
      actual = expr.call - befores[idx]
      next if actual == expected
      raise(message || "assert_difference failed: expected #{expected}, got #{actual}")
    end
    result
  end

  def assert_no_difference(expression, message = nil, &block)
    if expression.is_a?(Hash)
      pairs = expression.transform_values { 0 }
      assert_difference(pairs, message, &block)
    else
      assert_difference(expression, 0, message, &block)
    end
  end

  # Minitest's `Test#run` hook so test concerns that wrap a test via
  # `def run; SomeService.stub(...) { super }; end` run around `setup`,
  # the test method, and `teardown` just as Minitest executes them.
  def run
    @__rh_run_body ? @__rh_run_body.call : self
  end

  def __rh_run_with(&block)
    prev = @__rh_run_body
    @__rh_run_body = block
    run
  ensure
    @__rh_run_body = prev
  end

  # Preserve the exact `ActiveJob::ENQUEUE_ONLY` nesting depth across nested
  # `perform_enqueued_jobs` blocks (the shared helper pops unconditionally and
  # pushes in `ensure`, leaking an extra sentinel whenever a nested call pops
  # from an already-empty stack).
  def perform_enqueued_jobs(only: [], &block)
    if block.nil?
      ActiveJob.perform_held(only)
      return nil
    end
    saved = ActiveJob::ENQUEUE_ONLY.length
    prev_performing_block = Fiber[:rh_performing_enqueued_jobs_block]
    ActiveJob::ENQUEUE_ONLY.clear
    Fiber[:rh_performing_enqueued_jobs_block] = true
    begin
      block.call
    ensure
      Fiber[:rh_performing_enqueued_jobs_block] = prev_performing_block
      ActiveJob::ENQUEUE_ONLY.clear
      saved.times { ActiveJob.enqueue_without_running }
    end
  end

  # Rails' `ActiveSupport::Testing::ErrorReporterAssertions` (`capture_error_reports`,
  # `assert_error_reported`, `assert_no_error_reported`) is mixed in below on `TestBase`.

  def self.inherited(subclass)
    super
    subclass.prepend(RoundhouseAfterTeardown)
  end

  # Rails' ActiveSupport::Testing::Assertions#assert_difference and
  # #assert_no_difference: on CRuby, support String expressions (evaluated in
  # the block's binding), Arrays of expressions, and Hashes of
  # expression => delta alongside callables, and return the block's value.
  def assert_difference(expression, *args, &block)
    if expression.is_a?(Hash)
      message = args[0]
      expectations = expression.to_a
    else
      difference = args.empty? ? 1 : args[0]
      message = args[1]
      exprs = expression.is_a?(Array) ? expression : [expression]
      expectations = exprs.map { |expr| [expr, difference] }
    end

    evaluate = ->(expr) {
      expr.respond_to?(:call) ? expr.call : eval(expr.to_s, block.binding)
    }

    before = expectations.map { |expr, _| evaluate.call(expr) }
    retval = block.call
    expectations.each_with_index do |(expr, expected), idx|
      actual = evaluate.call(expr) - before[idx]
      next if actual == expected
      label = expr.respond_to?(:call) ? "expression" : expr.inspect
      raise(message || "assert_difference failed for #{label}: expected #{expected}, got #{actual}")
    end
    retval
  end

  def assert_no_difference(expression, message = nil, &block)
    if expression.is_a?(Hash)
      assert_difference(expression.transform_values { 0 }, message, &block)
    else
      assert_difference(expression, 0, message, &block)
    end
  end
end

# Share `ActiveJob.performed` and `Broadcasts` log across threads in CRuby
# test mode behind Mutexes so integration tests that spawn an in-process
# threaded HTTP server (e.g. `Puma::Server.new(Rails.application)`) observe
# jobs enqueued and Turbo Streams broadcast by server worker threads.
if defined?(ActiveJob)
  module ActiveJob
    TEST_PERFORMED_LOCK = Mutex.new unless const_defined?(:TEST_PERFORMED_LOCK, false)
    TEST_PERFORMED = [] unless const_defined?(:TEST_PERFORMED, false)

    def self.record_performed(job_name)
      TEST_PERFORMED_LOCK.synchronize do
        TEST_PERFORMED << job_name
        unless @__rh_in_perform_held || enqueue_only
          klass = begin
            Object.const_get(job_name)
          rescue NameError
            job_name
          end
          PERFORMED_CRUBY << {
            job: klass,
            "job_class" => job_name,
            args: [],
            "arguments" => [],
            at: nil,
            "at" => nil
          }
        end
      end
      nil
    end

    def self.performed
      TEST_PERFORMED_LOCK.synchronize { TEST_PERFORMED.dup }
    end
  end
end

if defined?(Broadcasts)
  module Broadcasts
    TEST_LOG_LOCK = Mutex.new unless const_defined?(:TEST_LOG_LOCK, false)
    TEST_LOG = [] unless const_defined?(:TEST_LOG, false)

    def self.reset_log!
      return nil unless Thread.current == Thread.main
      TEST_LOG_LOCK.synchronize { TEST_LOG.clear }
      nil
    end

    def self.log
      TEST_LOG_LOCK.synchronize { TEST_LOG.dup }
    end

    def self.log_append(entry)
      TEST_LOG_LOCK.synchronize { TEST_LOG << entry }
      nil
    end
  end
end

# Rails' `ActionView::TestCase` view-rendering surface on CRuby:
# `render(inline: / partial: / layout:)`, `flash`, `tag`, `content_tag`, `raw`,
# `h`, and populating `@__response` so `assert_select` inspects rendered output.
module ActionView
  class TestCase
    include RequestDispatch if defined?(RequestDispatch)
    prepend RoundhouseSelectorAssertions if defined?(RoundhouseSelectorAssertions)
    include ActionView::Helpers::NumberHelper if defined?(ActionView::Helpers::NumberHelper)
    attr_reader :rendered

    def setup
      super
      ctrl = ActionController::Base.new
      if defined?(ActionDispatch::Request)
        ctrl.request = ActionDispatch::Request.for(
          { "REQUEST_METHOD" => "GET", "PATH_INFO" => "/", "HTTP_HOST" => "test.host", "QUERY_STRING" => "" },
          {}
        )
      end
      ctrl.request_path = "/" if ctrl.respond_to?(:request_path=)
      ActionController::Current.controller = ctrl
      ActionController::Current.request = ctrl.request if ActionController::Current.respond_to?(:request=)
      ActionView::ViewHelpers.reset_slots! if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:reset_slots!)
    end

    def request
      ActionController::Current.controller.request
    end

    def view
      self
    end

    def content_for(name, content = nil, options = nil, flush: false, &block)
      if content.nil? && block.nil?
        return ActionView::ViewHelpers.content_for_get(name.to_sym)
      end
      val = block ? block.call : content
      escaped = val.nil? ? "" : ActionView::ViewHelpers.html_escape(val.to_s)
      if flush && ActionView::ViewHelpers.respond_to?(:content_for_replace)
        ActionView::ViewHelpers.content_for_replace(name.to_sym, escaped)
      else
        ActionView::ViewHelpers.content_for_set(name.to_sym, escaped)
      end
      nil
    end

    def content_for?(name)
      ActionView::ViewHelpers.content_for?(name.to_sym)
    end

    def image_path(source, skip_pipeline: false)
      ActionView::ViewHelpers.image_path(source, skip_pipeline: skip_pipeline)
    end

    def asset_path(source, skip_pipeline: false)
      ActionView::ViewHelpers.asset_path(source, skip_pipeline: skip_pipeline)
    end

    def flash
      ActionController::Current.controller.flash
    end

    def tag(*args, **kwargs, &block)
      if args.empty? && kwargs.empty? && block.nil?
        ActionView::TagBuilder.new
      else
        ActionView::ViewHelpers.tag(*args, **kwargs, &block)
      end
    end

    def content_tag(name, content_or_options = nil, options = nil, escape = true, &block)
      if block
        body = block.call
        opts = content_or_options.is_a?(Hash) ? content_or_options : {}
        if !escape || ActionView::ViewHelpers.html_safe_value?(body)
          SafeString.new(ActionView::ViewHelpers.content_tag_html(name, body.to_s, opts))
        else
          SafeString.new(ActionView::ViewHelpers.content_tag(name, body, opts))
        end
      else
        opts = options.is_a?(Hash) ? options : {}
        if !escape || ActionView::ViewHelpers.html_safe_value?(content_or_options)
          SafeString.new(ActionView::ViewHelpers.content_tag_html(name, content_or_options.to_s, opts))
        else
          SafeString.new(ActionView::ViewHelpers.content_tag(name, content_or_options, opts))
        end
      end
    end

    def raw(value)
      ActionView::ViewHelpers.raw(value)
    end

    def h(value)
      ActionView::ViewHelpers.html_escape(value)
    end

    def render(options = nil, locals_arg = nil, **kwargs, &block)
      html = ActionView::ViewHelpers.render_view_dynamic(
        options,
        locals_arg,
        controller: ActionController::Current.controller,
        context: self,
        **kwargs,
        &block
      )
      @rendered = html
      @__response = ActionResponse.new(
        status: 200,
        body: html.to_s,
        location: nil,
        flash: flash,
        cookies: ActionController::CookieJar.new
      )
      @html_document = nil
      @rh_nokogiri_doc = nil if instance_variable_defined?(:@rh_nokogiri_doc)
      html
    end
  end
end

# Provide `Minitest::Assertion` on CRuby so tests rescuing assertion errors or
# checking `assert_raises(Minitest::Assertion)` resolve the constant cleanly.
unless defined?(Minitest::Assertion)
  module Minitest
    class Assertion < StandardError
    end
  end
end

# CRuby `assert_redirected_to` parity: supports Regexp expectations and
# Rails' optional 2nd failure-message String argument while retaining the
# hand-written 2nd ActionResponse form (`assert_redirected_to "/x", res`).
module RoundhouseRedirectAssertions
  def assert_redirected_to(expected_path, response_or_message = nil)
    if response_or_message.respond_to?(:redirect?)
      response = response_or_message
      message = nil
    else
      response = @__response
      message = response_or_message
    end
    unless response.redirect?
      detail = "expected a redirect, got status=#{response.status} location=#{response.location.inspect}"
      raise(message ? "#{message}: #{detail}" : detail)
    end
    raw_location = response.location.to_s
    actual = redirection_url_for_assertion(raw_location)
    matched = if expected_path.is_a?(Regexp)
      raw_location.match?(expected_path) || actual.match?(expected_path)
    else
      redirection_url_for_assertion(expected_path.to_s) == actual
    end
    unless matched
      detail = "expected redirect to #{expected_path.inspect}, got #{response.location.inspect}"
      raise(message ? "#{message}: #{detail}" : detail)
    end
  end
end

# Support Rack::Test::UploadedFile constructed from either a filesystem path
# String (with optional `original_filename:`) or an IO / StringIO object.
module Rack
  module Test
    class UploadedFile < ActionDispatch::Http::UploadedFile
      def initialize(path_or_io, content_type = "text/plain", _binary = false, original_filename: nil)
        if path_or_io.is_a?(String)
          data = File.binread(path_or_io)
          name = original_filename || File.basename(path_or_io)
          super(data, name, content_type)
        else
          name = original_filename || (path_or_io.respond_to?(:path) ? File.basename(path_or_io.path) : "upload")
          super(path_or_io.read, name, content_type)
        end
      end
    end
  end
end

# CRuby `ActiveJob::TestHelper#enqueued_jobs` / `#performed_jobs` with nested
# closure-binding unwrapping (so wrappers around `work` such as deserialization
# context guards do not hide `perform_later`'s captured arguments) and trailing
# default `nil` optional-argument trimming.
module ActiveJob
  PERFORMED_CRUBY = [] unless const_defined?(:PERFORMED_CRUBY)

  class << self
    def __rh_unwrap_held_binding(work)
      return nil unless work.respond_to?(:binding)
      b = work.binding
      depth = 0
      while depth < 8 && b.local_variable_defined?(:work)
        inner = b.local_variable_get(:work)
        break unless inner.respond_to?(:binding) && !inner.equal?(work)
        work = inner
        b = inner.binding
        depth += 1
      end
      b
    rescue StandardError
      nil
    end

    def __rh_extract_held_args(klass, work)
      cur = work
      depth = 0
      while cur.respond_to?(:binding) && depth < 8
        if defined?(ActiveJob::HELD_SERIALIZED) && (meta = ActiveJob::HELD_SERIALIZED[cur.object_id]) && meta.key?("_rh_raw_args")
          raw_a = meta["_rh_raw_args"] || []
          raw_kw = meta["_rh_raw_kwargs"] || {}
          return raw_kw.empty? ? raw_a.dup : (raw_a + [raw_kw])
        end
        b = cur.binding
        break unless b.local_variable_defined?(:work)
        inner = b.local_variable_get(:work)
        break unless inner.respond_to?(:binding) && !inner.equal?(cur)
        cur = inner
        depth += 1
      end
      b = __rh_unwrap_held_binding(work)
      return [] if b.nil?
      if b.local_variable_defined?(:raw_args) && b.local_variable_get(:raw_args).is_a?(Array)
        raw_a = b.local_variable_get(:raw_args)
        raw_kw = b.local_variable_defined?(:raw_kwargs) && b.local_variable_get(:raw_kwargs).is_a?(Hash) ? b.local_variable_get(:raw_kwargs) : {}
        return raw_kw.empty? ? raw_a.dup : (raw_a + [raw_kw])
      end
      if klass.is_a?(Class) && klass.respond_to?(:perform_later)
        params = klass.method(:perform_later).parameters
        pos = []
        opt_flags = []
        kwargs = {}
        params.each do |kind, pname|
          next unless pname && b.local_variable_defined?(pname)
          val = b.local_variable_get(pname)
          case kind
          when :req
            pos << val
            opt_flags << false
          when :opt
            pos << val
            opt_flags << true
          when :rest
            Array(val).each do |item|
              pos << item
              opt_flags << false
            end
          when :keyreq
            kwargs[pname] = val
          when :key
            kwargs[pname] = val unless val.nil?
          when :keyrest
            kwargs.merge!(val) if val.is_a?(Hash)
          end
        end
        while !pos.empty? && opt_flags.last && pos.last.nil?
          pos.pop
          opt_flags.pop
        end
        pos << kwargs unless kwargs.empty?
        pos
      else
        b.local_variables.map { |pname| b.local_variable_get(pname) }
      end
    rescue StandardError
      []
    end

    def __rh_cruby_job_entry(name, at, work)
      klass = begin
        Object.const_get(name)
      rescue NameError
        name
      end
      meta = defined?(ActiveJob::HELD_SERIALIZED) ? ActiveJob::HELD_SERIALIZED[work.object_id] : nil
      has_raw_args = meta.is_a?(Hash) && meta.key?("_rh_raw_args")
      has_serialized_args = !has_raw_args && meta.is_a?(Hash) && meta["arguments"].is_a?(Array)
      args = if has_raw_args
        raw_a = meta["_rh_raw_args"] || []
        raw_kw = meta["_rh_raw_kwargs"] || {}
        raw_kw.empty? ? raw_a.dup : (raw_a + [raw_kw])
      elsif has_serialized_args
        if defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:deserialize)
          begin
            ActiveJob::Arguments.deserialize(meta["arguments"])
          rescue StandardError
            meta["arguments"].dup
          end
        else
          meta["arguments"].dup
        end
      else
        __rh_extract_held_args(klass, work)
      end
      scheduled = at && at > 0.0 ? at : nil
      serialized_args = if has_serialized_args
        meta["arguments"].dup
      elsif defined?(ActiveJob::Arguments) && ActiveJob::Arguments.respond_to?(:serialize)
        begin
          ActiveJob::Arguments.serialize(args)
        rescue StandardError
          args
        end
      else
        args
      end
      entry = {
        job: klass,
        "job_class" => name,
        args: args,
        "arguments" => serialized_args,
        at: scheduled,
        "at" => scheduled,
        "scheduled_at" => (scheduled ? Time.at(scheduled).utc.iso8601(9) : nil)
      }
      if meta.is_a?(Hash)
        meta.each do |k, v|
          next if k == "_rh_raw_args" || k == "_rh_raw_kwargs"
          next if k == "job_class" || k == "arguments" || k == "at" || k == "scheduled_at"
          entry[k] = v
        end
      end
      entry
    end

    unless method_defined?(:__rh_shared_perform_held)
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
            ActiveJob::HELD_SERIALIZED.delete(work.object_id) if defined?(ActiveJob::HELD_SERIALIZED)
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
  end

  module TestHelper
    unless method_defined?(:enqueued_jobs)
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
      end
    end
  end
end

module RequestDispatch
  prepend RoundhouseRedirectAssertions
end

# CRuby `ActionCable::Connection::TestCase#connect` parity: accepts optional
# path, `headers:`, `params:`, `cookies:`, `session:`, and `env:` keyword arguments.
if defined?(ActionCable::Connection::TestCase)
  module ActionCable
    module Connection
      class TestCase
        def connect(path = "/cable", headers: {}, params: {}, cookies: nil, session: nil, env: nil)
          jar = cookies || self.cookies
          sock = ActionCable::Connection::TestSocket.new(
            ActionCable::Connection::TestSocket.build_request(path.to_s, cookies: jar)
          )
          @__socket = sock
          conn = ActionCable::Connection.build(jar)
          path_str = path.to_s
          path_info, query_string = path_str.split("?", 2)
          req_env = {
            "REQUEST_METHOD" => "GET",
            "PATH_INFO" => path_info.empty? ? "/cable" : path_info,
            "QUERY_STRING" => query_string.to_s
          }
          if env.is_a?(Hash)
            env.each { |k, v| req_env[k.to_s] = v }
          end
          ActionDispatch::Http::Headers.new(req_env).merge!(headers) if headers.is_a?(Hash)
          req = ActionDispatch::Request.new(req_env, params.is_a?(Hash) ? params : {})
          if session.is_a?(Hash)
            sess = ActionDispatch::Session.new
            session.each { |k, v| sess[k.to_s] = v }
            req.session = sess
          end
          conn.request = req if conn.respond_to?(:request=)
          conn.transport = sock
          conn.connect
          @__connection = conn
          nil
        end
      end
    end
  end
end

# CRuby RequestDispatch parity:
# 1. Serve static files under `public/` on GET/HEAD ahead of routing, matching
#    ActionDispatch::Static (`config.ru` and `integration_session_cruby.rb`).
# 2. Populate `response.headers["set-cookie"]` from pending cookies and
#    CookieStore session/flash updates, matching Rack/Rails response headers.
if defined?(RequestDispatch)
  module RequestDispatchCrubyParity
    PUBLIC_MIME_TYPES = {
      ".html" => "text/html; charset=utf-8",
      ".htm"  => "text/html; charset=utf-8",
      ".js"   => "text/javascript; charset=utf-8",
      ".mjs"  => "text/javascript; charset=utf-8",
      ".css"  => "text/css; charset=utf-8",
      ".json" => "application/json; charset=utf-8",
      ".svg"  => "image/svg+xml",
      ".png"  => "image/png",
      ".jpg"  => "image/jpeg",
      ".jpeg" => "image/jpeg",
      ".gif"  => "image/gif",
      ".webp" => "image/webp",
      ".ico"  => "image/x-icon",
      ".txt"  => "text/plain; charset=utf-8",
      ".xml"  => "application/xml; charset=utf-8",
      ".ttf"  => "font/ttf",
      ".otf"  => "font/otf",
      ".woff" => "font/woff",
      ".woff2" => "font/woff2",
      ".eot"  => "application/vnd.ms-fontobject"
    }.freeze

    def _rh_dispatch_rack_endpoint(matched, env, method, params, as, headers)
      return false unless RouteTable.respond_to?(:rack_endpoint)
      rk_env = env.dup
      rk_env["action_dispatch.request.path_parameters"] = matched.path_params.transform_keys(&:to_sym)
      cookie_jar = respond_to?(:cookies) ? cookies : nil
      if rk_env["HTTP_COOKIE"].to_s.empty? && cookie_jar && !cookie_jar.to_h.empty?
        rk_env["HTTP_COOKIE"] = cookie_jar.to_h.map { |k, v| "#{k}=#{CgiIo.url_encode(v.to_s)}" }.join("; ")
      end
      if method == "GET" || method == "HEAD"
        if params.is_a?(Hash) && !params.empty?
          extra_q = ActionView::ViewHelpers.to_query(stringify_keys(params))
          unless extra_q.empty?
            cur_q = rk_env["QUERY_STRING"].to_s
            rk_env["QUERY_STRING"] = cur_q.empty? ? extra_q : "#{cur_q}&#{extra_q}"
          end
        end
        rk_env["rack.input"] ||= StringIO.new("")
        rk_env["CONTENT_LENGTH"] ||= "0"
      else
        raw_body = if params.is_a?(String)
          params
        elsif params.is_a?(Hash) && !params.empty?
          if as == :json || json_body?(headers)
            rk_env["CONTENT_TYPE"] ||= "application/json"
            JSON.generate(stringify_keys(params))
          else
            rk_env["CONTENT_TYPE"] ||= "application/x-www-form-urlencoded"
            ActionView::ViewHelpers.to_query(stringify_keys(params))
          end
        else
          ""
        end
        rk_env["rack.input"] = StringIO.new(raw_body)
        rk_env["CONTENT_LENGTH"] = raw_body.bytesize.to_s
      end
      rk_status, rk_headers, rk_body = RouteTable.rack_endpoint(matched.action, rk_env)
      rk_text = +""
      begin
        rk_body.each { |chunk| rk_text << chunk.to_s } if rk_body.respond_to?(:each)
      ensure
        rk_body.close if rk_body.respond_to?(:close)
      end
      rk_hdrs = {}
      set_cookies = []
      (rk_headers || {}).each do |k, v|
        down = k.to_s.downcase
        if down == "set-cookie"
          if v.is_a?(Array)
            set_cookies.concat(v)
          else
            set_cookies.concat(v.to_s.split("\n"))
          end
          rk_hdrs["set-cookie"] = v.is_a?(Array) ? v.join("\n") : v.to_s
        else
          rk_hdrs[k.to_s] = v
        end
      end
      resp_cookie_writes = {}
      set_cookies.each do |line|
        pair = line.to_s.split(";", 2).first.to_s
        eq = pair.index("=")
        next if eq.nil?
        cname = pair[0, eq].strip
        cval = pair[(eq + 1)..].to_s.strip
        next if cname.empty?
        if line.to_s.downcase.include?("max-age=0") || cval.empty?
          cookie_jar.delete(cname) if cookie_jar
          resp_cookie_writes.delete(cname)
        else
          decoded = CgiIo.url_decode(cval)
          cookie_jar[cname] = decoded if cookie_jar
          resp_cookie_writes[cname] = decoded
        end
      end
      jar_snapshot = cookie_jar ? cookie_jar.to_h : resp_cookie_writes
      @__response = ActionResponse.new(
        status: rk_status.to_i,
        body: rk_text,
        location: rk_hdrs["Location"] || rk_hdrs["location"],
        flash: ActionDispatch::Flash.new,
        cookies: ActionController::CookieJar.new(jar_snapshot),
        content_type: (rk_hdrs["Content-Type"] || rk_hdrs["content-type"] || "text/html").to_s,
        headers: rk_hdrs,
      )
      @response = @__response
      @html_document = nil
      true
    end

    def _rh_show_all_exceptions?
      return false unless defined?(Rails) && Rails.respond_to?(:application) && Rails.application.respond_to?(:env_config)
      cfg = Rails.application.env_config
      cfg.is_a?(Hash) && cfg["action_dispatch.show_exceptions"] == :all && !cfg["action_dispatch.show_detailed_exceptions"]
    end

    def _rh_exceptions_app
      return nil unless defined?(Rails) && Rails.respond_to?(:application)
      app = Rails.application
      if app.respond_to?(:exceptions_app)
        ea = app.exceptions_app
        return ea if ea
      end
      if app.respond_to?(:config) && app.config.respond_to?(:exceptions_app)
        return app.config.exceptions_app
      end
      nil
    end

    def _rh_dispatch_custom_rack_app(rack_app, method, path, params, headers, as, raw_env)
      path = integration_request_path(path)
      match_path, _, query = path.partition("#")[0].partition("?")
      match_path = "/" if match_path.empty?
      env = {
        "REQUEST_METHOD" => method.to_s.upcase,
        "SCRIPT_NAME" => "",
        "PATH_INFO" => match_path,
        "QUERY_STRING" => query.to_s,
        "HTTP_HOST" => (respond_to?(:host) ? host : "www.example.com"),
        "REMOTE_ADDR" => "127.0.0.1",
        "HTTP_USER_AGENT" => "Roundhouse Test",
        "rack.url_scheme" => (respond_to?(:https?) && https? ? "https" : "http"),
      }
      env["HTTPS"] = "on" if respond_to?(:https?) && https?
      cookie_jar = cookies
      if cookie_jar && !cookie_jar.to_h.empty?
        env["HTTP_COOKIE"] = cookie_jar.to_h.map { |k, v| "#{k}=#{CgiIo.url_encode(v.to_s)}" }.join("; ")
      end
      if headers.is_a?(Hash)
        headers.each do |k, v|
          ek = env_key(k.to_s)
          env[ek] = v.to_s
        end
      end
      if raw_env.is_a?(Hash)
        raw_env.each { |k, v| env[k.to_s] = v }
      end
      body_str = +""
      if as == :json && !params.nil?
        env["CONTENT_TYPE"] ||= "application/json"
        body_str = params.is_a?(String) ? params : JSON.generate(params)
      elsif params.is_a?(String)
        body_str = params
      elsif params.is_a?(Hash) && !params.empty?
        if env["REQUEST_METHOD"] == "GET" || env["REQUEST_METHOD"] == "HEAD"
          extra_q = ActiveSupport.to_query(params)
          env["QUERY_STRING"] = env["QUERY_STRING"].empty? ? extra_q : "#{env["QUERY_STRING"]}&&#{extra_q}".gsub("&&", "&") unless extra_q.empty?
        else
          # Preserve UploadedFile / nested Ruby objects alongside form data via
          # `roundhouse.test_params`, stringify-keyed like Rack multipart parse.
          stringify = lambda do |val|
            if val.is_a?(Hash)
              val.each_with_object({}) { |(hk, hv), acc| acc[hk.to_s] = stringify.call(hv) }
            elsif val.is_a?(Array)
              val.map { |item| stringify.call(item) }
            elsif defined?(ActionDispatch::Http::UploadedFile) && val.is_a?(ActionDispatch::Http::UploadedFile)
              val
            elsif defined?(Rack::Test::UploadedFile) && val.is_a?(Rack::Test::UploadedFile)
              val
            elsif val.nil? || val == true || val == false
              val
            else
              val.to_s
            end
          end
          env["roundhouse.test_params"] = stringify.call(params)
        end
      end
      env["CONTENT_LENGTH"] = body_str.bytesize.to_s unless body_str.empty?
      env["rack.input"] = StringIO.new(body_str)

      st, resp_headers, chunks = rack_app.call(env)
      body = +""
      chunks.each { |c| body << c.to_s } if chunks.respond_to?(:each)
      chunks.close if chunks.respond_to?(:close)
      hdrs = {}
      set_cookies = []
      (resp_headers || {}).each do |k, v|
        down = k.to_s.downcase
        if down == "set-cookie"
          if v.is_a?(Array)
            set_cookies.concat(v)
          else
            set_cookies.concat(v.to_s.split("\n"))
          end
          hdrs["set-cookie"] = v.is_a?(Array) ? v.join("\n") : v.to_s
        else
          hdrs[k.to_s] = v
        end
      end
      set_cookies.each do |line|
        pair = line.to_s.split(";", 2).first.to_s
        eq = pair.index("=")
        next if eq.nil?
        cname = pair[0, eq].strip
        cval = pair[(eq + 1)..].to_s.strip
        next if cname.empty?
        if line.to_s.downcase.include?("max-age=0") || cval.empty?
          cookie_jar.delete(cname)
        else
          cookie_jar[cname] = CgiIo.url_decode(cval)
        end
      end
      ct = (hdrs["Content-Type"] || hdrs["content-type"] || "text/html; charset=utf-8").to_s
      loc = hdrs["Location"] || hdrs["location"]
      @__request = env["roundhouse.request"] if env["roundhouse.request"]
      @__response = ActionResponse.new(
        status: st.to_i,
        body: body,
        location: loc,
        flash: ActionDispatch::Flash.new,
        cookies: ActionController::CookieJar.new(cookie_jar.to_h),
        content_type: ct,
        headers: hdrs,
      )
      @response = @__response
      @html_document = nil
      @__response
    end

    def _rh_dispatch_exceptions_app(status, exc, method, headers, raw_env)
      exc_app = _rh_exceptions_app
      return nil unless exc_app && exc_app.respond_to?(:call)
      exc_env = {
        "REQUEST_METHOD" => method.to_s,
        "PATH_INFO" => "/#{status}",
        "QUERY_STRING" => "",
        "HTTP_HOST" => (respond_to?(:host) ? host : "www.example.com"),
        "REMOTE_ADDR" => "127.0.0.1",
        "action_dispatch.exception" => exc,
        "action_dispatch.original_path" => "",
      }
      if headers.is_a?(Hash)
        headers.each { |k, v| exc_env[env_key(k.to_s)] = v.to_s }
      end
      if raw_env.is_a?(Hash)
        raw_env.each { |k, v| exc_env[k.to_s] = v }
      end
      exc_env["PATH_INFO"] = "/#{status}"
      exc_env["action_dispatch.exception"] = exc
      st, resp_headers, chunks = exc_app.call(exc_env)
      body = +""
      begin
        chunks.each { |c| body << c.to_s } if chunks.respond_to?(:each)
      ensure
        chunks.close if chunks.respond_to?(:close)
      end
      hdrs = {}
      resp_headers.each { |k, v| hdrs[k.to_s] = v } if resp_headers.is_a?(Hash)
      ct = (hdrs["Content-Type"] || hdrs["content-type"] || "text/html; charset=utf-8").to_s
      @__response = ActionResponse.new(
        status: st.to_i,
        body: body,
        location: hdrs["Location"] || hdrs["location"],
        flash: ActionDispatch::Flash.new,
        cookies: ActionController::CookieJar.new({}),
        content_type: ct,
        headers: hdrs,
      )
      @response = @__response
      @html_document = nil
      @__response
    end

    def _rh_expand_bracket_params(params)
      return params unless params.is_a?(Hash) && params.keys.any? { |k| k.is_a?(String) && k.include?("[") }
      out = {}
      merge_val = lambda do |target, keys, val|
        k = keys.first
        if keys.length == 1
          if k == ""
            arr = target.is_a?(Array) ? target : []
            if val.is_a?(Array)
              arr.concat(val)
            else
              arr << val
            end
            arr
          elsif target[k].is_a?(Hash) && val.is_a?(Hash)
            target[k] = target[k].merge(val)
            target
          else
            target[k] = val
            target
          end
        else
          nxt = keys[1]
          if nxt == ""
            target[k] = [] unless target[k].is_a?(Array)
            if keys.length == 2
              if val.is_a?(Array)
                target[k].concat(val)
              else
                target[k] << val
              end
            else
              h = {}
              merge_val.call(h, keys[2..], val)
              target[k] << h
            end
          else
            target[k] = {} unless target[k].is_a?(Hash)
            merge_val.call(target[k], keys[1..], val)
          end
          target
        end
      end
      params.each do |raw_k, raw_v|
        ks = raw_k.to_s
        if ks.include?("[")
          head, rest_s = ks.split("[", 2)
          parts = [head]
          rest_s.scan(/([^\]]*)\]\[?/) { |m| parts << m[0] }
          merge_val.call(out, parts, raw_v)
        else
          val = raw_v.is_a?(Hash) ? raw_v.transform_keys(&:to_s) : raw_v
          if out[ks].is_a?(Hash) && val.is_a?(Hash)
            out[ks] = out[ks].merge(val)
          else
            out[ks] = val
          end
        end
      end
      out
    end

    def dispatch_request(method, path, *rest, **kwargs)
      @__answered_error = false
      if rest[0].is_a?(Hash) && rest[0].keys.any? { |k| k.is_a?(String) && k.include?("[") }
        rest = rest.dup
        rest[0] = _rh_expand_bracket_params(rest[0])
      end
      if method == "GET" || method == "HEAD"
        root_dir = defined?(Rails) ? Rails.root.to_s : Dir.pwd
        match_path = path.to_s.partition("?").first.sub(/\Ahttps?:\/\/[^\/]+/i, "")
        full_path = nil
        if match_path.start_with?("/assets/") || match_path == "/icon.png" || match_path == "/icon.svg"
          static_root = File.expand_path("static", root_dir)
          candidate = File.expand_path(match_path.sub(/\A\//, ""), static_root)
          if candidate.start_with?("#{static_root}/") && File.file?(candidate)
            full_path = candidate
          end
        end
        if full_path.nil? && defined?(ActionController::PublicFiles)
          file = ActionController::PublicFiles.lookup(match_path)
          unless file.empty?
            candidate = File.join(root_dir, "public", file)
            full_path = candidate if File.file?(candidate)
          end
        end
        if full_path
          ext = File.extname(full_path).downcase
          ct = PUBLIC_MIME_TYPES.fetch(ext, "application/octet-stream")
          body = method == "HEAD" ? "" : File.binread(full_path)
          body = body.force_encoding(Encoding::UTF_8) if ct.include?("charset=utf-8") && body.dup.force_encoding(Encoding::UTF_8).valid_encoding?
          resp_headers = { "content-type" => ct }
          @__response = ActionResponse.new(
            status: 200,
            body: body,
            location: nil,
            flash: ActionDispatch::Flash.new,
            cookies: ActionController::CookieJar.new({}),
            content_type: ct,
            headers: resp_headers,
          )
          @response = @__response
          @html_document = nil
          return @__response
        end
      end
      if %w[POST PATCH PUT DELETE].include?(method) && rest[0].is_a?(Hash) && rest[2] != :json
        headers = rest[1].is_a?(Hash) ? rest[1] : {}
        raw_env = rest[3].is_a?(Hash) ? rest[3] : {}
        has_ct = headers.keys.any? { |k| k.to_s.downcase.tr("_", "-") == "content-type" } ||
                 raw_env.keys.any? { |k| k.to_s.downcase.tr("_", "-") == "content-type" }
        unless has_ct
          rest = rest.dup
          rest[1] = headers if rest.length < 2
          rest[2] = nil if rest.length < 3
          rest[3] = raw_env.merge("CONTENT_TYPE" => "application/x-www-form-urlencoded")
        end
      end
      headers_arg = rest[1].is_a?(Hash) ? rest[1] : {}
      raw_env_arg = rest[3].is_a?(Hash) ? rest[3] : {}
      if respond_to?(:app, true) && defined?(ActionDispatch::IntegrationTest)
        custom_app = send(:app)
        if custom_app && !custom_app.equal?(Rails.application) && custom_app.respond_to?(:call)
          return _rh_dispatch_custom_rack_app(custom_app, method, path, rest[0], headers_arg, rest[2], raw_env_arg)
        end
      end
      begin
        res = super
      rescue StandardError => e
        if _rh_show_all_exceptions? && _rh_exceptions_app
          status = if e.message.to_s.start_with?("No route matches ")
            404
          elsif defined?(ActionDispatch::ExceptionWrapper)
            ActionDispatch::ExceptionWrapper.status_code_for_exception(e.class.name)
          else
            500
          end
          return _rh_dispatch_exceptions_app(status, e, method, headers_arg, raw_env_arg)
        end
        raise
      end
      if _rh_show_all_exceptions? && _rh_exceptions_app && @__answered_error
        return _rh_dispatch_exceptions_app(@__response.status, nil, method, headers_arg, raw_env_arg)
      end
      res
    end

    def run_controller(controller, *rest)
      session_before = if defined?(ActionDispatch::CookieStore) && @__session
        ActionDispatch::CookieStore.payload(@__session)
      end
      flash_before = @__flash
      res = super
      session_skipped = controller.request && controller.request.respond_to?(:session_options) && controller.request.session_options[:skip] == true
      if session_skipped
        @__flash = flash_before
      end
      extra = @__response && @__response.instance_variable_get(:@extra_headers)
      if extra.is_a?(Hash) && !extra.keys.any? { |k| k.to_s.downcase == "set-cookie" }
        lines = []
        pending = controller.cookies.pending
        pending.each do |k, v|
          if controller.cookies.deleted?(k)
            lines << "#{k}=; path=/; max-age=0"
          else
            lines << "#{k}=#{v}; path=/"
          end
        end
        if !session_skipped && defined?(ActionDispatch::CookieStore) && controller.session
          session_key = Rails.application.session_cookie_key
          if !pending.key?(session_key)
            has_flash = controller.flash && !controller.flash.to_persisted.empty?
            session_after = ActionDispatch::CookieStore.payload(controller.session)
            if session_after != session_before || has_flash
              temp = ActionDispatch::Session.new
              if temp.respond_to?(:_rh_set_session_id) && controller.session.respond_to?(:id)
                temp._rh_set_session_id(controller.session.id)
              end
              controller.session.to_hash.each { |sk, sv| temp[sk] = sv }
              ActionDispatch::CookieStore.commit_flash(temp, controller.flash) if has_flash
              encoded = ActionDispatch::CookieStore.cookie_value(temp, session_key)
              lines << "#{session_key}=#{encoded}; path=/; httponly"
            end
          end
        end
        extra["set-cookie"] = lines.join("\n") unless lines.empty?
      end
      res
    end
  end

  RequestDispatch.prepend(RequestDispatchCrubyParity)
end

# Populate `request.raw_post` / `RAW_POST_DATA` / `CONTENT_LENGTH` for
# integration test requests sent with `as: :json` and a Hash `params:`,
# matching Rails' `ActionDispatch::Integration::RequestHelpers`.
if defined?(RequestDispatch)
  module RequestDispatch
    def encode_json_request_body(body_params)
      JSON.generate(body_params)
    end
  end
end

# Delegate `controller_path` from the fresh `ActionController::Base` installed by
# `ActionView::TestCase#setup` back to the test instance when the test defines
# `controller_path` (e.g. `define_singleton_method(:controller_path) { path }` in
# helper unit tests).
if defined?(ActionView::TestCase)
  module ActionView
    class TestCase
      # Every view helper is the test case's own method in Rails.
      include ActionView::ViewDynamicDispatch

      alias_method :__rh_shared_view_setup, :setup unless method_defined?(:__rh_shared_view_setup)

      def setup
        __rh_shared_view_setup
        ActionView::ViewHelpers.reset_slots! if defined?(ActionView::ViewHelpers) && ActionView::ViewHelpers.respond_to?(:reset_slots!)
        test_case = self
        ctrl = ActionController::Current.controller
        if ctrl && !ctrl.respond_to?(:__rh_view_test_case_delegated)
          ctrl.define_singleton_method(:__rh_view_test_case_delegated) { true }
          ctrl.define_singleton_method(:controller_path) do
            test_case.respond_to?(:controller_path) ? test_case.controller_path : super()
          end
        end
      end
    end
  end
end

# Defer malformed JSON body parse errors until `params` is actually accessed,
# matching Rails' lazy `ActionDispatch::Request#request_parameters` parsing so
# endpoints that read `request.raw_post` directly (e.g. JSON-RPC / MCP) run and
# render their own parse-error response while actions reading `params` still
# raise `ActionController::BadRequest` -> HTTP 400.
class RoundhouseBadJsonParams
  IMPLICIT_COERCIONS = %i[to_ary to_str to_hash to_io marshal_dump _dump].freeze

  def initialize(fallback)
    @fallback = fallback
  end

  def __rh_bad_json_params?
    true
  end

  def inspect
    "#<RoundhouseBadJsonParams>"
  end

  def _raise_bad_json!
    raise ActionController::BadRequest.new("Invalid JSON body")
  end

  def [](_k); _raise_bad_json!; end
  def []=(_k, _v); _raise_bad_json!; end
  def fetch(*_a, **_kw); _raise_bad_json!; end
  def dig(*_a); _raise_bad_json!; end
  def key?(_k); _raise_bad_json!; end
  def include?(_k); _raise_bad_json!; end
  def require(*_a); _raise_bad_json!; end
  def expect(*_a); _raise_bad_json!; end
  def permit(*_a); _raise_bad_json!; end
  def slice(*_a); _raise_bad_json!; end
  def except(*_a); _raise_bad_json!; end
  def keys; _raise_bad_json!; end
  def values; _raise_bad_json!; end
  def empty?; _raise_bad_json!; end
  def to_h; _raise_bad_json!; end
  def to_unsafe_h; _raise_bad_json!; end
  def each(&_b); _raise_bad_json!; end
  def method_missing(_m, *_a, **_kw, &_b); _raise_bad_json!; end
  def respond_to_missing?(m, _p = false); !IMPLICIT_COERCIONS.include?(m); end
end

if defined?(Params)
  module RoundhouseBadJsonParamsWrap
    def wrap(params, request, key, use_include, include, exclude)
      return params if params.is_a?(RoundhouseBadJsonParams)
      super
    end
  end
  Params.singleton_class.prepend(RoundhouseBadJsonParamsWrap)
end

if defined?(RequestDispatch)
  module RequestDispatch
    def process(method, path, params: {}, headers: {}, env: {}, xhr: false, as: nil)
      dispatch_request(
        method.to_s.upcase,
        path,
        params.nil? ? {} : params,
        xhr_headers(headers.nil? ? {} : headers, xhr),
        as,
        env.nil? ? {} : env
      )
    end

    def bad_json_params(merged)
      RoundhouseBadJsonParams.new(merged)
    end

    def defer_bad_json?
      true
    end
  end
end

# In Rails' test environment, `ActiveSupport::ErrorReporter#report` with no
# subscribers does not write `error.message` to `Rails.logger` (so code that
# intentionally logs a redacted summary and then calls `Rails.error.report`
# never leaks raw exception messages into the logger).
if defined?(ActiveSupport::ErrorReporter)
  class ActiveSupport::ErrorReporter
    private

    def log_unsubscribed(_error, _severity)
      nil
    end
  end
end

# Route compiler-lowered `ActiveRecord::Relation.new(Model).where(...)` back
# through `Model.where(...)` while a test actively stubs `:where` on `Model`
# via Minitest's `Model.stub(:where, ...)`. Zero overhead when no `:where`
# stub is active.
module RoundhouseTestStubWhere
  STUBBED_WHERE = {}.compare_by_identity
  STUBBED_RELATION_METHODS = {}.compare_by_identity
  STUBBED_ASSOC_METHODS = {}
  RELATION_STUB_NAMES = %i[where find_by find_by! find_or_initialize_by find_or_create_by find_or_create_by!].freeze
  KW_HASH_STUB_NAMES = %i[where find_by find_by! create create! find_or_initialize_by find_or_create_by find_or_create_by!].freeze

  def stub(name, val_or_callable, *block_args, **block_kwargs, &block)
    sym = name.to_sym
    if sym == :set && is_a?(Class) && defined?(ActiveJob::Base) && self < ActiveJob::Base && respond_to?(:perform_later_with)
      job_klass = self
      proxy_plw = lambda do |at, queue, *a, **kw|
        opts = {}
        opts[:wait_until] = Time.at(at) if at && at.to_f > 0.0
        opts[:queue] = queue if queue && !queue.to_s.empty?
        configured = job_klass.set(**opts)
        kw.empty? ? configured.perform_later(*a) : configured.perform_later(*a, **kw)
      end
      return super(name, val_or_callable, *block_args, **block_kwargs) do |*b_args|
        job_klass.stub(:perform_later_with, proxy_plw) { block.call(*b_args) }
      end
    end
    assoc_owner = nil
    assoc_name = nil
    if defined?(ActiveRecord::Relation) && is_a?(ActiveRecord::Relation)
      assoc_owner = instance_variable_get(:@__assoc_owner) if instance_variable_defined?(:@__assoc_owner)
      assoc_name = instance_variable_get(:@__assoc_name) if instance_variable_defined?(:@__assoc_name)
    elsif defined?(ActiveRecord::Associations::UnloadedCollectionProxy) && is_a?(ActiveRecord::Associations::UnloadedCollectionProxy)
      assoc_owner = _assoc_owner
      assoc_name = _assoc_name
    end
    if assoc_owner && assoc_name
      key = [assoc_owner.object_id, assoc_name.to_sym]
      map = (STUBBED_ASSOC_METHODS[key] ||= {})
      had_prev = map.key?(sym)
      prev_val = map[sym]
      map[sym] = val_or_callable
      begin
        return super(name, val_or_callable, *block_args, **block_kwargs, &block)
      ensure
        if had_prev
          map[sym] = prev_val
        else
          map.delete(sym)
          STUBBED_ASSOC_METHODS.delete(key) if map.empty?
        end
      end
    end
    if KW_HASH_STUB_NAMES.include?(sym) && is_a?(Class) && defined?(ActiveRecord::Base) && self < ActiveRecord::Base
      if val_or_callable.respond_to?(:call) && val_or_callable.respond_to?(:parameters)
        params = val_or_callable.parameters
        has_kw = params.any? { |kind, _| kind == :keyrest || kind == :key || kind == :keyreq }
        has_pos = params.any? { |kind, _| kind == :req || kind == :opt || kind == :rest }
        if has_kw && !has_pos
          orig_callable = val_or_callable
          val_or_callable = lambda do |*a, **kw, &b|
            if kw.empty? && a.length == 1 && a[0].is_a?(Hash) && !a[0].empty? && a[0].keys.all? { |k| k.is_a?(Symbol) }
              orig_callable.call(**a[0], &b)
            elsif kw.empty?
              orig_callable.call(*a, &b)
            else
              orig_callable.call(*a, **kw, &b)
            end
          end
        end
      end
    end
    if RELATION_STUB_NAMES.include?(sym) && is_a?(Class) && defined?(ActiveRecord::Base) && self < ActiveRecord::Base
      if val_or_callable.respond_to?(:call)
        target_model = self
        inner_callable = val_or_callable
        val_or_callable = lambda do |*a, **kw, &b|
          active = (Thread.current[:__rh_in_rel_stub] ||= {})
          key = [target_model.object_id, sym]
          prev_in = active[key]
          active[key] = true
          begin
            kw.empty? ? inner_callable.call(*a, &b) : inner_callable.call(*a, **kw, &b)
          ensure
            prev_in ? (active[key] = prev_in) : active.delete(key)
          end
        end
      end
      map = (STUBBED_RELATION_METHODS[self] ||= {})
      prev = map[sym]
      map[sym] = true
      STUBBED_WHERE[self] = true if sym == :where
      begin
        super(name, val_or_callable, *block_args, **block_kwargs, &block)
      ensure
        if prev
          map[sym] = prev
        else
          map.delete(sym)
          STUBBED_RELATION_METHODS.delete(self) if map.empty?
          STUBBED_WHERE.delete(self) if sym == :where
        end
      end
    else
      super(name, val_or_callable, *block_args, **block_kwargs, &block)
    end
  end
end
Object.prepend(RoundhouseTestStubWhere) if Object.method_defined?(:stub)

# Forward compiler-lowered `ActiveSupport.date_current(...)` back through
# `Date.current` while a test actively stubs `Date.stub(:current, ...)`.
if defined?(Date) && defined?(ActiveSupport) && ActiveSupport.respond_to?(:date_current)
  module RoundhouseDateCurrentStubHook
    def stub(name, *rest, **kw, &block)
      if name.to_sym == :current
        prev = Thread.current[:__rh_date_current_stubbed]
        Thread.current[:__rh_date_current_stubbed] = true
        begin
          super
        ensure
          Thread.current[:__rh_date_current_stubbed] = prev
        end
      else
        super
      end
    end
  end
  Date.singleton_class.prepend(RoundhouseDateCurrentStubHook) if Date.respond_to?(:stub)

  module RoundhouseActiveSupportDateCurrentStub
    def date_current(*args)
      if Thread.current[:__rh_date_current_stubbed] && !Thread.current[:__rh_in_date_current_stub]
        Thread.current[:__rh_in_date_current_stub] = true
        begin
          return Date.current
        ensure
          Thread.current[:__rh_in_date_current_stub] = false
        end
      end
      super
    end
  end
  ActiveSupport.singleton_class.prepend(RoundhouseActiveSupportDateCurrentStub)
end

if defined?(ActiveRecord::Relation)
  module RoundhouseRelationStubWhere
    def _rh_unscoped_stub_active?(sym)
      return false if RoundhouseTestStubWhere::STUBBED_RELATION_METHODS.empty?
      map = RoundhouseTestStubWhere::STUBBED_RELATION_METHODS[@model]
      return false unless map && map[sym]
      active = Thread.current[:__rh_in_rel_stub]
      return false if active && active[[@model.object_id, sym]]
      @wheres.empty? && @joins.empty? && @orders.empty? &&
        @limit.nil? && @offset.nil? && @select_sql.nil? && @groups.empty? &&
        @havings.empty? && @from.nil? && !@distinct && !@null
    end

    def _rh_assoc_stub_for(sym)
      return nil if RoundhouseTestStubWhere::STUBBED_ASSOC_METHODS.empty?
      owner = instance_variable_defined?(:@__assoc_owner) ? instance_variable_get(:@__assoc_owner) : nil
      aname = instance_variable_defined?(:@__assoc_name) ? instance_variable_get(:@__assoc_name) : nil
      return nil unless owner && aname
      key = [owner.object_id, aname.to_sym]
      map = RoundhouseTestStubWhere::STUBBED_ASSOC_METHODS[key]
      return nil unless map && map.key?(sym)
      active = Thread.current[:__rh_in_assoc_stub]
      return nil if active && active[[key, sym]]
      [key, map[sym]]
    end

    def _rh_invoke_assoc_stub(hit, sym, args, kwargs, blk)
      key, target = hit
      active = (Thread.current[:__rh_in_assoc_stub] ||= {})
      active[[key, sym]] = true
      begin
        if target.respond_to?(:call)
          kwargs.empty? ? target.call(*args, &blk) : target.call(*args, **kwargs, &blk)
        else
          target
        end
      ensure
        active.delete([key, sym])
      end
    end

    def where(condition = nil, *args, **kwargs)
      if (hit = _rh_assoc_stub_for(:where))
        call_args = condition.nil? && args.empty? ? [] : [condition, *args]
        return _rh_invoke_assoc_stub(hit, :where, call_args, kwargs, nil)
      end
      if _rh_unscoped_stub_active?(:where)
        return kwargs.empty? ? @model.where(condition, *args) : (condition.nil? ? @model.where(**kwargs) : @model.where(condition, *args, **kwargs))
      end
      kwargs.empty? ? super(condition, *args) : (condition.nil? ? super(kwargs) : super(condition, *args, kwargs))
    end

    %i[create create! build new delete_all destroy_all count exists? first last to_a].each do |meth|
      define_method(meth) do |*args, **kwargs, &blk|
        if (hit = _rh_assoc_stub_for(meth))
          return _rh_invoke_assoc_stub(hit, meth, args, kwargs, blk)
        end
        kwargs.empty? ? super(*args, &blk) : super(*args, **kwargs, &blk)
      end
    end

    %i[find_by find_by! find_or_initialize_by find_or_create_by find_or_create_by!].each do |meth|
      define_method(meth) do |*args, **kwargs, &blk|
        if (hit = _rh_assoc_stub_for(meth))
          return _rh_invoke_assoc_stub(hit, meth, args, kwargs, blk)
        end
        if _rh_unscoped_stub_active?(meth)
          call_args = args
          if kwargs.empty? && args.length == 2 && args[0].is_a?(Hash) && args[1].is_a?(Hash)
            call_args = [args[0]]
          end
          return kwargs.empty? ? @model.public_send(meth, *call_args, &blk) : @model.public_send(meth, *call_args, **kwargs, &blk)
        end
        kwargs.empty? ? super(*args, &blk) : super(*args, **kwargs, &blk)
      end
    end
  end
  ActiveRecord::Relation.prepend(RoundhouseRelationStubWhere)
end

if defined?(ActiveRecord::Associations::UnloadedCollectionProxy)
  module RoundhouseUnloadedProxyStub
    %i[create create! build new where find_by find_by! delete_all destroy_all count exists? first last to_a].each do |meth|
      define_method(meth) do |*args, **kwargs, &blk|
        unless RoundhouseTestStubWhere::STUBBED_ASSOC_METHODS.empty?
          owner = _assoc_owner
          aname = _assoc_name
          if owner && aname
            key = [owner.object_id, aname.to_sym]
            map = RoundhouseTestStubWhere::STUBBED_ASSOC_METHODS[key]
            active = Thread.current[:__rh_in_assoc_stub]
            if map && map.key?(meth) && !(active && active[[key, meth]])
              target = map[meth]
              active = (Thread.current[:__rh_in_assoc_stub] ||= {})
              active[[key, meth]] = true
              begin
                return target.respond_to?(:call) ? (kwargs.empty? ? target.call(*args, &blk) : target.call(*args, **kwargs, &blk)) : target
              ensure
                active.delete([key, meth])
              end
            end
          end
        end
        kwargs.empty? ? super(*args, &blk) : super(*args, **kwargs, &blk)
      end
    end
  end
  ActiveRecord::Associations::UnloadedCollectionProxy.prepend(RoundhouseUnloadedProxyStub)
end

# Rails 8.1 `ActiveSupport::Testing::ErrorReporterAssertions`: capture and
# assert errors reported through `Rails.error` (`ActiveSupport::ErrorReporter`).
module ActiveSupport
  if defined?(ErrorReporter) && !ErrorReporter.const_defined?(:ErrorReport, false)
    class ErrorReporter
      ErrorReport = Struct.new(:error, :handled, :severity, :context, :source, keyword_init: true) do
        def handled?
          !!handled
        end
      end
    end
  end

  module Testing
    module ErrorReporterAssertions
      def capture_error_reports(error_class = StandardError, &block)
        captured = []
        collector = Object.new
        collector.define_singleton_method(:report) do |error, handled:, severity:, context:, source: nil|
          if error.is_a?(error_class)
            captured << ActiveSupport::ErrorReporter::ErrorReport.new(
              error: error,
              handled: handled,
              severity: severity,
              context: context,
              source: source
            )
          end
        end
        reporter = defined?(Rails) && Rails.respond_to?(:error) ? Rails.error : ActiveSupport.error_reporter
        reporter.subscribe(collector) if reporter
        begin
          block.call if block
        ensure
          reporter.unsubscribe(collector) if reporter
        end
        captured
      end

      def assert_error_reported(error_class = StandardError, message = nil, &block)
        reports = capture_error_reports(error_class, &block)
        return reports.first unless reports.empty?
        detail = "Expected #{error_class} to be reported, but none was reported"
        raise Minitest::Assertion, (message ? "#{message}: #{detail}" : detail)
      end

      def assert_no_error_reported(error_class = Exception, message = nil, &block)
        reports = capture_error_reports(error_class, &block)
        return nil if reports.empty?
        matched = reports.first
        detail = "Expected no #{error_class} to be reported, but #{matched.error.class}: #{matched.error.message} was reported"
        raise Minitest::Assertion, (message ? "#{message}: #{detail}" : detail)
      end
    end
  end
end

if defined?(ActionDispatch::IntegrationTest)
  class ActionDispatch::IntegrationTest
    class << self
      def app
        return @app if defined?(@app) && !@app.nil?
        if superclass.respond_to?(:app)
          inherited = superclass.app
          return inherited unless inherited.nil?
        end
        Rails.application
      end

      def app=(value)
        @app = value
      end
    end

    def app
      self.class.app
    end
  end
end

TestBase.include(ActiveSupport::Testing::ErrorReporterAssertions) if defined?(TestBase)

# Rails 8.1's `ActionDispatch::Response#headers` returns a Rack 3 `Rack::Headers`
# (case-insensitive key lookup with lowercase stored keys), so tests reading
# `response.headers["Allow"]`, `response.headers["WWW-Authenticate"]`, or
# `response.headers["content-type"]` all resolve uniformly.
if defined?(ActionResponse)
  class ActionResponse
    class CaseInsensitiveHeaders < Hash
      def [](key)
        super(key.to_s.downcase)
      end

      def []=(key, value)
        super(key.to_s.downcase, value)
      end

      def key?(key)
        super(key.to_s.downcase)
      end
      alias_method :include?, :key?
      alias_method :has_key?, :key?

      def fetch(key, *args, &block)
        super(key.to_s.downcase, *args, &block)
      end

      def delete(key, &block)
        super(key.to_s.downcase, &block)
      end
    end

    def headers
      out = defined?(Rack::Headers) ? Rack::Headers.new : CaseInsensitiveHeaders.new
      out["content-type"] = @content_type
      @extra_headers.each { |k, v| out[k.to_s.downcase] = v unless k.to_s.downcase == "content-type" }
      out["location"] = @location unless @location.nil?
      out
    end
  end
end

module Minitest
  class AbstractReporter
    def start; end
    def prerecord(*); end
    def record(*); end
    def report; end
    def passed?; true; end
  end unless const_defined?(:AbstractReporter, false)
end

if defined?(TestBase) && !TestBase.method_defined?(:name)
  class TestBase
    attr_writer :name

    def name
      @name || @__rh_current_test_name || self.class.name
    end
  end
end

# `require gem`, with the features Roundhouse's CRuby runtime stands in for (and what is under them) left out.
_rh_require_over_runtime = lambda do |gem, provided|
  original = Kernel.instance_method(:require)
  Kernel.define_method(:require) do |path|
    str = path.to_s
    return false if str == provided || str.start_with?("#{provided}/")
    original.bind_call(self, path)
  end
  Kernel.send(:module_function, :require)
  begin
    require gem
  ensure
    Kernel.define_method(:require, original)
    Kernel.send(:module_function, :require)
  end
end

# Load FactoryBot definitions when the emitted tree carries `test/factories` or `spec/factories` (a folder, or
# one `.rb` file) and the `factory_bot` gem is available. Guard ActiveSupport requires while loading `factory_bot`
# so it binds to Roundhouse's CRuby runtime instead of pulling real `activesupport` on top of it.
_rh_factory_paths = [
  File.expand_path("factories", __dir__),
  File.expand_path("../spec/factories", __dir__),
].select { |path| File.directory?(path) || File.file?("#{path}.rb") }
# The I18n methods the faker gem calls. The app's own calls are lowered, so the runtime has none of these; a key under
# `faker.` is read from the gem's locale files, then the app's, as Rails orders them.
module RoundhouseFakerI18n
  attr_writer :load_path

  def load_path
    @load_path ||= []
  end

  def with_locale(locale = nil)
    previous = enter_locale(locale)
    yield
  ensure
    leave_locale(previous)
  end

  def translate(key, **options)
    path = normalize_key(key.to_s).split(".")
    return translate_any(key, options, "", false, options[:raise] == true) unless path.first == "faker"
    locale = (options[:locale] || self.locale).to_s
    found = path.reduce(faker_translations(locale)) { |node, name| node.is_a?(Hash) ? node[name.to_sym] : nil }
    return found unless found.nil?
    message = "Translation missing: #{locale}.#{path.join(".")}"
    raise I18n::MissingTranslationData, message if options[:raise]
    message
  end

  private

  # One locale at a time: the gem carries some 300 files, and a test process reads one or two languages.
  def faker_translations(locale)
    (@faker_translations ||= {})[locale] ||= begin
      merge = ->(_key, old, new) { old.is_a?(Hash) && new.is_a?(Hash) ? old.merge(new, &merge) : new }
      files = load_path + Dir[File.expand_path("../config/locales/**/*.yml", __dir__)].sort
      files.uniq.reduce({}) do |tree, file|
        next tree unless File.foreach(file).any? { |line| line.match?(/\A["']?#{Regexp.escape(locale)}["']?:/) }
        own = YAML.unsafe_load_file(file, symbolize_names: true)[locale.to_sym]
        own.is_a?(Hash) ? tree.merge(own.slice(:faker), &merge) : tree
      end
    end
  end
end

# `RH_FAKER`: a test names `Faker` (`project::apply_test_gem_wiring`). A factory that does says so itself.
_rh_factory_files = _rh_factory_paths.flat_map { |path| ["#{path}.rb", *Dir["#{path}/**/*.rb"]] }.select { |f| File.file?(f) }
if defined?(RH_FAKER) || _rh_factory_files.any? { |file| File.read(file).match?(/\bFaker::/) }
  begin
    I18n.extend(RoundhouseFakerI18n)
    _rh_require_over_runtime.call("faker", "i18n")
  rescue LoadError
    nil
  end
end

# `RH_FACTORY_BOT`: a test class includes `FactoryBot::Syntax::Methods` itself (`project::apply_test_gem_wiring`), so the
# gem is loaded with no definitions too, and an RSpec suite's other classes go without the module, as its `type:` filter says.
unless _rh_factory_paths.empty? && !defined?(RH_FACTORY_BOT)
  begin
    _rh_require_over_runtime.call("factory_bot", "active_support")
    FactoryBot.definition_file_paths = _rh_factory_paths
    FactoryBot.find_definitions
    _rh_own_includes = defined?(RH_FACTORY_BOT) && _rh_factory_paths.none? { |path| path.start_with?(__dir__) }
    TestBase.include(FactoryBot::Syntax::Methods) if !_rh_own_includes && defined?(TestBase) && !TestBase.ancestors.include?(FactoryBot::Syntax::Methods)
  rescue LoadError
    nil
  end
end
# Seed `schema_migrations` in the freshly-loaded test database with every
# migration version present under `db/migrate/` up to the version declared
# in `db/schema.rb` (`ActiveRecord::Schema[...].define(version: ...)`),
# matching Rails' `db:schema:load` (`assume_migrated_upto_version`) so
# `migration_context.run(:down, v)` and `schema_migration.versions` reflect
# the loaded schema immediately while leaving newer pending migrations unrun.
if defined?(ActiveRecord::SchemaMigration) && defined?(Rails) && Rails.respond_to?(:root)
  begin
    migrate_dir = File.join(Rails.root.to_s, "db", "migrate")
    schema_file = File.join(Rails.root.to_s, "db", "schema.rb")
    schema_version = if File.file?(schema_file)
      src = File.read(schema_file)
      if (sm_match = src.match(/ActiveRecord::Schema(?:\[[^\]]+\])?\.define\([^)]*version:\s*([\d_]+)/))
        sm_match[1].delete("_").to_i
      end
    end
    if schema_version && File.directory?(migrate_dir) && defined?(ActiveRecord::Base) && !ActiveRecord::Base.connection.table_exists?("schema_migrations")
      versions = Dir.children(migrate_dir).sort.filter_map do |entry|
        if (m = ActiveRecord::MigrationContext::FILENAME_PATTERN.match(entry)) && m[1].to_i <= schema_version
          m[1]
        end
      end
      unless versions.empty?
        sm = ActiveRecord::SchemaMigration.new
        sm.create_table
        versions.each { |ver| sm.create_version(ver) }
      end
    end
  rescue StandardError
    nil
  end
end
