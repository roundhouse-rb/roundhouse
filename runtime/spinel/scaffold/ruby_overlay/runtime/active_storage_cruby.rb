# frozen_string_literal: true
require "digest"
require "securerandom"

# Active Storage's per-load string work, on the CRuby/JRuby trees.
#
# `Blob.columns(alias)` built the same projection with a chain of String#+
# on every attachment load, and `BlobMetadata.int_field` walked a blob's
# metadata JSON one character at a time (a String per digit). Both run on
# every avatar and attachment the page touches. Shared runtime/ruby keeps
# the portable versions for the strict targets and Spinel.
module ActiveStorage
  class Blob
    COLUMNS_BY_ALIAS = {} # rubocop:disable Style/MutableConstant -- a memo, filled once per alias

    alias_method :_shared_initialize, :initialize

    def initialize(*args, **kwargs)
      if args.length == 7 && kwargs.empty?
        _shared_initialize(*args)
      else
        attrs = args.first.is_a?(Hash) ? args.first.merge(kwargs) : kwargs
        key = (attrs[:key] || attrs["key"] || "").to_s
        filename = (attrs[:filename] || attrs["filename"] || "").to_s
        content_type = (attrs[:content_type] || attrs["content_type"] || "").to_s
        byte_size = (attrs[:byte_size] || attrs["byte_size"] || 0).to_i
        raw_meta = attrs[:metadata] || attrs["metadata"]
        metadata = raw_meta.is_a?(BlobMetadata) ? raw_meta : BlobMetadata.new(0, 0)
        checksum = (attrs[:checksum] || attrs["checksum"] || "").to_s
        id = (attrs[:id] || attrs["id"] || 0).to_i
        _shared_initialize(id, key, filename, content_type, byte_size, metadata, checksum)
      end
    end

    def persisted?
      !@id.nil? && @id != 0
    end

    def save!
      return true if persisted?
      data = @pending_upload_data
      if !data.nil?
        @key = Blob.respond_to?(:generate_key) ? Blob.generate_key(@filename, data.bytesize) : SecureRandom.base36(28) if @key.nil? || @key.empty?
        Blob.service.upload(@key, data)
      elsif @key.nil? || @key.empty?
        @key = Blob.respond_to?(:generate_key) ? Blob.generate_key(@filename, @byte_size.to_i) : SecureRandom.base36(28)
      end
      prev_id = @id
      @id = ActiveRecord.adapter.insert("active_storage_blobs", {
        "key" => @key,
        "filename" => @filename,
        "content_type" => @content_type,
        "metadata" => @metadata.respond_to?(:to_json) ? @metadata.to_json : "{}",
        "service_name" => "local",
        "byte_size" => @byte_size.to_i,
        "checksum" => @checksum,
        "created_at" => ActiveSupport.db_now,
      })
      @pending_upload_data = nil
      if defined?(::Db) && ::Db.respond_to?(:_txn_depth) && ::Db._txn_depth > 0
        @__rollback_id = prev_id
        @__rollback_pending_upload = data
        ::Db._txn_records << ActiveRecord::EnlistedRecord.new(self, 4)
      end
      true
    end

    def _rolled_back(kinds, _run_callback)
      _restore_kinds(kinds)
      nil
    end

    def _restore_kinds(_kinds)
      if defined?(@__rollback_id) && !@__rollback_id.nil?
        @id = @__rollback_id
        @pending_upload_data = @__rollback_pending_upload
      end
      _forget_rollback_state
      nil
    end

    def _forget_rollback_state
      @__rollback_id = nil
      @__rollback_pending_upload = nil
      nil
    end

    def save
      save!
    end

    # Lightweight ActiveRecord-like query chain over `active_storage_blobs`.
    class Relation
      include Enumerable

      def initialize(clauses = [])
        @clauses = clauses
      end

      def where(conditions = nil, *args)
        return self if conditions.nil?
        extra = build_clauses(conditions, args)
        Relation.new(@clauses + extra)
      end

      def to_a
        rows = ActiveRecord.adapter.select_rows(
          "SELECT #{Blob.columns("b")} FROM active_storage_blobs b#{where_sql}"
        )
        rows.map { |row| Blob.from_row(row) }
      end

      def each(&block)
        return to_a.each unless block_given?
        to_a.each(&block)
      end

      def first
        rows = ActiveRecord.adapter.select_rows(
          "SELECT #{Blob.columns("b")} FROM active_storage_blobs b#{where_sql} LIMIT 1"
        )
        rows.empty? ? nil : Blob.from_row(rows[0])
      end

      def last
        rows = ActiveRecord.adapter.select_rows(
          "SELECT #{Blob.columns("b")} FROM active_storage_blobs b#{where_sql} ORDER BY b.id DESC LIMIT 1"
        )
        rows.empty? ? nil : Blob.from_row(rows[0])
      end

      def count
        rows = ActiveRecord.adapter.select_rows(
          "SELECT COUNT(*) AS n FROM active_storage_blobs b#{where_sql}"
        )
        rows.empty? ? 0 : rows[0]["n"].to_i
      end

      def exists?
        rows = ActiveRecord.adapter.select_rows(
          "SELECT 1 AS one FROM active_storage_blobs b#{where_sql} LIMIT 1"
        )
        !rows.empty?
      end

      def pluck(*cols)
        return [] if cols.empty?
        proj = cols.map { |c| "b.#{c}" }.join(", ")
        rows = ActiveRecord.adapter.select_rows(
          "SELECT #{proj} FROM active_storage_blobs b#{where_sql}"
        )
        if cols.length == 1
          col = cols[0].to_s
          rows.map { |r| r[col] }
        else
          names = cols.map(&:to_s)
          rows.map { |r| names.map { |c| r[c] } }
        end
      end

      def index_by
        return to_enum(:index_by) unless block_given?
        out = {}
        to_a.each { |blob| out[yield(blob)] = blob }
        out
      end

      def find_by(conditions = nil, *args)
        where(conditions, *args).first
      end

      private

      def where_sql
        @clauses.empty? ? "" : " WHERE #{@clauses.join(" AND ")}"
      end

      def build_clauses(conditions, args)
        if conditions.is_a?(Hash)
          conditions.map do |k, v|
            col = "b.#{k}"
            if v.nil?
              "#{col} IS NULL"
            elsif v.is_a?(Array)
              v.empty? ? "1 = 0" : "#{col} IN (#{v.map { |x| ActiveRecord.adapter.escape_value(x) }.join(", ")})"
            else
              "#{col} = #{ActiveRecord.adapter.escape_value(v)}"
            end
          end
        elsif conditions.is_a?(String)
          sql = args.empty? ? conditions : ActiveRecord::Base.sanitize_sql([conditions, *args])
          [sql]
        else
          []
        end
      end
    end

    BLOB_COLUMNS = %w[id key filename content_type metadata service_name byte_size checksum created_at].freeze

    class << self
      alias_method :columns_uncached, :columns
      alias_method :_shared_create_and_upload!, :create_and_upload!

      # The projection depends only on the alias (`"b"`, `"blob"`): built
      # once per alias, and frozen.
      def columns(alias_prefix)
        COLUMNS_BY_ALIAS[alias_prefix] ||= columns_uncached(alias_prefix).freeze
      end

      def where(conditions = nil, *args)
        Relation.new.where(conditions, *args)
      end

      def all
        Relation.new
      end

      def pluck(*cols)
        Relation.new.pluck(*cols)
      end

      def exists?(conditions = :none)
        if conditions == :none
          Relation.new.exists?
        elsif conditions.is_a?(Hash)
          Relation.new.where(conditions).exists?
        elsif conditions.nil? || conditions == false
          false
        else
          Relation.new.where(id: conditions).exists?
        end
      end

      def transaction(isolation: nil, requires_new: nil, joinable: true, &block)
        ActiveRecord::Base.transaction(isolation: isolation, requires_new: requires_new, joinable: joinable, &block)
      end

      def create_and_upload!(*args, **kwargs)
        if args.length == 3 && kwargs.empty?
          _shared_create_and_upload!(args[0], args[1], args[2])
        else
          opts = args.first.is_a?(Hash) ? args.first.merge(kwargs) : kwargs
          io = opts[:io] || opts["io"]
          filename = (opts[:filename] || opts["filename"]).to_s
          raw_type = opts[:content_type] || opts["content_type"]
          content_type = raw_type.nil? ? ActiveStorage.content_type_for_filename(filename) : raw_type.to_s
          data = if io.is_a?(String)
            io
          else
            io.rewind if io.respond_to?(:rewind)
            io.read.to_s
          end
          _shared_create_and_upload!(data, filename, content_type)
        end
      end

      def build_after_unfurling(io:, filename:, content_type: nil, identify: true, metadata: nil, record: nil)
        _ = identify
        _ = record
        fname = filename.to_s
        ctype = if !content_type.nil?
          content_type.to_s
        elsif ActiveStorage.respond_to?(:content_type_for_filename)
          ActiveStorage.content_type_for_filename(fname)
        else
          "application/octet-stream"
        end
        data = if io.is_a?(String)
          io
        else
          io.rewind if io.respond_to?(:rewind)
          io.read.to_s
        end
        key = respond_to?(:generate_key) ? generate_key(fname, data.bytesize) : SecureRandom.base36(28)
        dims = defined?(ImageAnalyzer) && ImageAnalyzer.respond_to?(:dimensions) ? ImageAnalyzer.dimensions(data, ctype) : [0, 0]
        meta = metadata.is_a?(BlobMetadata) ? metadata : BlobMetadata.new(dims[0], dims[1])
        checksum = Digest::MD5.base64digest(data)
        blob = Blob.new(0, key, fname, ctype, data.bytesize, meta, checksum)
        blob.instance_variable_set(:@pending_upload_data, data)
        blob
      end

      # ActiveRecord-compatible `Blob.find_by(id: ...)` / `find_by(key: ...)`
      # used by `belongs_to :blob, class_name: "ActiveStorage::Blob"` and
      # direct lookups on CRuby.
      def find_by(conditions = nil, *args, **kwargs)
        adapter = ActiveRecord.adapter
        sql = +"SELECT #{columns("b")} FROM active_storage_blobs b"
        if conditions.is_a?(String)
          idx = 0
          clause = conditions.gsub("?") do
            val = args[idx]
            idx += 1
            adapter.escape_value(val)
          end
          sql << " WHERE #{clause}" unless clause.empty?
        else
          conds = conditions.is_a?(Hash) ? conditions.merge(kwargs) : kwargs
          unless conds.empty?
            clauses = []
            conds.each do |k, v|
              col = k.to_s
              raise ArgumentError, "Unknown ActiveStorage::Blob column: #{col}" unless BLOB_COLUMNS.include?(col)
              if v.nil?
                clauses << "b.#{col} IS NULL"
              elsif v.is_a?(Array)
                return nil if v.empty?
                escaped = v.map { |item| adapter.escape_value(item) }.join(", ")
                clauses << "b.#{col} IN (#{escaped})"
              else
                clauses << "b.#{col} = #{adapter.escape_value(v)}"
              end
            end
            sql << " WHERE " << clauses.join(" AND ")
          end
        end
        sql << " LIMIT 1"
        rows = adapter.select_rows(sql)
        rows.empty? ? nil : from_row(rows[0])
      end
    end

    # Rails ActiveRecord value equality: two Blob hydrations of the same
    # persisted row compare equal and hash identically.
    def ==(other)
      super || (other.instance_of?(self.class) && !@id.nil? && @id != 0 && other.id == @id)
    end
    alias_method :eql?, :==

    def hash
      !@id.nil? && @id != 0 ? [self.class, @id].hash : super
    end
  end

  if const_defined?(:Attachment)
    class Attachment
      def ==(other)
        super || (other.instance_of?(self.class) && !@id.nil? && @id != 0 && other.id == @id)
      end
      alias_method :eql?, :==

      def hash
        !@id.nil? && @id != 0 ? [self.class, @id].hash : super
      end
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
  end

  # Full Enumerable & block/enumerator parity on CRuby for `has_many_attached`
  # and `<attr>_attachments` proxies (e.g. `ActionText::RichText#embeds_attachments`).
  class AttachedMany
    include Enumerable
    # Not the shared runtime's loops on CRuby: Enumerable's keep the blockless Enumerator and `find`'s fallback.
    remove_method :select, :reject, :find, :filter_map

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

if defined?(ActionText::Attachment)
  module ActionText
    class Attachment
      def self.from_attachable(attachable, attributes = {})
        attrs = {}
        if attachable.respond_to?(:attachable_sgid)
          attrs["sgid"] = attachable.attachable_sgid.to_s
        elsif attachable.respond_to?(:to_sgid)
          attrs["sgid"] = attachable.to_sgid.to_s
        end
        if defined?(ActiveStorage::Blob) && attachable.is_a?(ActiveStorage::Blob)
          attrs["content-type"] = attachable.content_type.to_s unless attachable.content_type.to_s.empty?
          attrs["filename"] = attachable.filename.to_s unless attachable.filename.to_s.empty?
          attrs["filesize"] = attachable.byte_size.to_s unless attachable.byte_size.nil?
          meta = attachable.metadata
          w = meta.is_a?(Hash) ? (meta["width"] || meta[:width]) : (meta.respond_to?(:[]) ? meta[:width] : nil)
          h = meta.is_a?(Hash) ? (meta["height"] || meta[:height]) : (meta.respond_to?(:[]) ? meta[:height] : nil)
          attrs["width"] = w.to_s if w && w.to_i > 0
          attrs["height"] = h.to_s if h && h.to_i > 0
        elsif attachable.respond_to?(:content_type)
          ct = attachable.content_type.to_s
          attrs["content-type"] = ct unless ct.empty?
        end
        if attributes.is_a?(Hash)
          attributes.each { |k, v| attrs[k.to_s.tr("_", "-")] = v.to_s unless v.nil? }
        end
        new(attrs)
      end

      def to_html
        parts = @attributes.map do |k, v|
          escaped = v.to_s.gsub("&", "&amp;").gsub("\"", "&quot;").gsub("<", "&lt;").gsub(">", "&gt;")
          "#{k}=\"#{escaped}\""
        end
        attr_str = parts.empty? ? "" : " " + parts.join(" ")
        "<#{self.class.tag_name}#{attr_str}></#{self.class.tag_name}>"
      end
    end
  end
end
