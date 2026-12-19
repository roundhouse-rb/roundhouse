# frozen_string_literal: true

require "json"

# Active Storage's per-load string work, on the CRuby/JRuby trees.
#
# `Blob.columns(alias)` built the same projection with a chain of String#+
# on every attachment load, and `BlobMetadata.int_field` walked a blob's
# metadata JSON one character at a time (a String per digit). Both run on
# every avatar and attachment the page touches. Shared runtime/ruby keeps
# the portable versions for the strict targets and Spinel.
module ActiveStorage
  class << self
    def analyzers
      @analyzers ||= []
    end

    attr_writer :analyzers
  end

  class Analyzer
    def self.accept?(_blob)
      false
    end

    def self.analyze_later?
      true
    end

    attr_reader :blob

    def initialize(blob)
      @blob = blob
    end

    def metadata
      {}
    end

    class NullAnalyzer < Analyzer
      def self.accept?(_blob)
        true
      end

      def self.analyze_later?
        false
      end
    end
  end

  class Blob
    COLUMNS_BY_ALIAS = {} # rubocop:disable Style/MutableConstant -- a memo, filled once per alias

    class << self
      alias_method :columns_uncached, :columns

      # The projection depends only on the alias (`"b"`, `"blob"`): built
      # once per alias, and frozen.
      def columns(alias_prefix)
        COLUMNS_BY_ALIAS[alias_prefix] ||= columns_uncached(alias_prefix).freeze
      end
    end

    def metadata=(value)
      @metadata = value.is_a?(BlobMetadata) ? value : BlobMetadata.from_hash(value)
    end

    def analyzed?
      !!(@metadata && @metadata[:analyzed])
    end

    def analyze
      analyzer_class = ActiveStorage.analyzers.detect { |klass| klass.accept?(self) } || ActiveStorage::Analyzer::NullAnalyzer
      extracted = analyzer_class.new(self).metadata
      merged = (@metadata ? @metadata.to_h : {}).merge(extracted).merge("analyzed" => true)
      @metadata = BlobMetadata.from_hash(merged)
      if @id && @id != 0
        ActiveRecord.adapter.update("active_storage_blobs", @id, { "metadata" => @metadata.to_json })
      end
      nil
    end

    def analyze_later
      analyze
    end

    def persisted?
      !@id.nil? && @id != 0
    end
  end

  class BlobMetadata
    INT_FIELD_PATTERNS = {} # rubocop:disable Style/MutableConstant -- a memo, filled once per name

    # The digits right after `"name":`, as the shared walker reads them
    # (0 when the field is absent or not a number).
    def self.int_field(json, name)
      pattern = (INT_FIELD_PATTERNS[name] ||= /"#{Regexp.escape(name)}":(\d+)/)
      m = pattern.match(json)
      m.nil? ? 0 : m[1].to_i
    end

    def self.from_hash(hash)
      h = {}
      (hash || {}).each { |k, v| h[k.to_s] = v }
      w = h["width"].to_i
      ht = h["height"].to_i
      meta = new(w, ht)
      meta.instance_variable_set(:@extra, h)
      meta
    end

    def self.parse(json)
      return new(0, 0) if json.nil? || json.empty?
      parsed = JSON.parse(json)
      return from_hash(parsed) if parsed.is_a?(Hash)
      new(int_field(json, "width"), int_field(json, "height"))
    rescue JSON::ParserError
      new(int_field(json, "width"), int_field(json, "height"))
    end

    alias_method :rh_shared_bracket, :[]
    alias_method :rh_shared_to_json, :to_json

    def [](key)
      k = key.to_s
      if defined?(@extra) && @extra
        return @extra[k] if @extra.key?(k)
      end
      return true if k == "analyzed" || k == "identified"
      rh_shared_bracket(key.to_sym)
    end

    def []=(key, value)
      @extra ||= to_h
      k = key.to_s
      @extra[k] = value
      @width = value.to_i if k == "width"
      @height = value.to_i if k == "height"
      value
    end

    def key?(key)
      to_h.key?(key.to_s)
    end

    def to_h
      base = if defined?(@extra) && @extra
               @extra.dup
             else
               h = { "identified" => true, "analyzed" => true }
               h["width"] = @width if @width && @width != 0
               h["height"] = @height if @height && @height != 0
               h
             end
      base
    end

    def merge(other)
      merged = to_h
      (other || {}).each { |k, v| merged[k.to_s] = v }
      self.class.from_hash(merged)
    end

    def to_json(*_args)
      return rh_shared_to_json unless defined?(@extra) && @extra
      JSON.generate(@extra)
    end
  end

  # Full Enumerable & block/enumerator parity on CRuby for `has_many_attached`
  # and `<attr>_attachments` proxies (e.g. `ActionText::RichText#embeds_attachments`).
  class AttachedMany
    include Enumerable

    def each(&block)
      return attachments.each unless block_given?
      attachments.each(&block)
    end

    def map(&block)
      return attachments.map unless block_given?
      attachments.map(&block)
    end

    def any?(*args, &block)
      attachments.any?(*args, &block)
    end

    def count(*args, &block)
      attachments.count(*args, &block)
    end
  end
end
