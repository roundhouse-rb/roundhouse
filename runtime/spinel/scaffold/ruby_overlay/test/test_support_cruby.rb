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
    root = values.first.is_a?(String) ? (@__select_root || document_root_element) : values.shift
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

# CRuby selector assertions and `process_action.action_controller`
# instrumentation on every request dispatched through `RequestDispatch`.
module RequestDispatch
  prepend RoundhouseSelectorAssertions

  module CrubyControllerInstrumentation
    def dispatch_controller_action(controller, action)
      @html_document = nil
      @__select_root = nil
      begin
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
      ensure
        ActiveSupport.reset_current_attributes!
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
  def setup
    ActiveSupport.reset_current_attributes!
    super
  end

  def teardown
    super
  ensure
    @html_document = nil
    @__select_root = nil
    ActiveSupport.reset_current_attributes!
    after_teardown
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

  def self.inherited(subclass)
    super
    subclass.prepend(RoundhouseAfterTeardown)
  end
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
