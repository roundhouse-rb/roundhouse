# frozen_string_literal: true
require "digest"
require "securerandom"
require "tempfile"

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

  class Service
    # Accept either an IO (matching Rails' `service.upload(key, io, checksum:)`)
    # or a raw String, and instrument `service_upload.active_storage` so tests
    # subscribing to ActiveStorage upload notifications see each stored key.
    def upload(key, io, checksum: nil, **_options)
      payload = { key: key, checksum: checksum, service: "Disk" }
      write_bytes = lambda do
        bytes = io.respond_to?(:read) ? io.read : io.to_s
        ensure_dir(root + "/" + key[0, 2].to_s + "/" + key[2, 2].to_s)
        File.binwrite(path_for(key), bytes)
      end
      if defined?(ActiveSupport::Notifications)
        ActiveSupport::Notifications.instrument("service_upload.active_storage", payload) { write_bytes.call }
      else
        write_bytes.call
      end
      nil
    end

    # Rails reads 5 MB at a time, so a caller never holds a large file whole.
    def download(key)
      return File.binread(path_for(key)) unless block_given?

      File.open(path_for(key), "rb") do |file|
        while (chunk = file.read(5 * 1024 * 1024))
          yield chunk
        end
      end
    end
  end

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

    def self.find(id)
      rows = ActiveRecord.adapter.select_rows(
        "SELECT " + columns("b") + ' FROM "active_storage_blobs" b WHERE b.id = ' +
        ActiveRecord.adapter.escape_value(id) + " LIMIT 1"
      )
      rows.length == 0 ? nil : from_row(rows[0])
    end

    def self.exists?(id = nil)
      if id.nil?
        count > 0
      else
        !find(id).nil?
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
        Blob.service.upload(@key, StringIO.new(data), checksum: @checksum)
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

      # Memoize the disk service instance on CRuby so `ActiveStorage::Blob.service.stub(...)`
      # intercepts uploads through the same object returned to callers.
      def service
        @service ||= Service.new
      end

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

      # Pass a StringIO and `checksum:` to `service.upload` on CRuby so Rails
      # service stubs (`service.stub(:upload, ->(key, io, **) { io.read })`)
      # and `service_upload.active_storage` subscribers match Rails. Supports
      # both positional `(data, filename, content_type)` and keyword/Hash
      # (`io:`, `filename:`, `content_type:`) forms.
      def create_and_upload!(*args, **kwargs)
        if args.length == 3 && kwargs.empty?
          source = args[0]
          fname = args[1].to_s
          raw_type = args[2]
        else
          opts = args.first.is_a?(Hash) ? args.first.merge(kwargs) : kwargs
          source = opts.key?(:io) || opts.key?("io") ? (opts[:io] || opts["io"]) : args[0]
          fname = (opts[:filename] || opts["filename"] || args[1]).to_s
          raw_type = opts.key?(:content_type) ? opts[:content_type] : (opts.key?("content_type") ? opts["content_type"] : args[2])
        end
        ctype = raw_type.nil? ? ActiveStorage.content_type_for_filename(fname) : raw_type.to_s
        bytes = if source.is_a?(String)
          source
        elsif source.respond_to?(:read)
          source.rewind if source.respond_to?(:rewind)
          source.read.to_s
        else
          source.to_s
        end
        key = generate_key(fname, bytes.bytesize)
        key = SecureRandom.base36(28) if service.exist?(key)
        dims = ImageAnalyzer.dimensions(bytes, ctype)
        metadata = BlobMetadata.new(dims[0], dims[1])
        checksum = Digest::MD5.base64digest(bytes)
        existed_before = service.exist?(key)
        service.upload(key, StringIO.new(bytes), checksum: checksum)
        begin
          id = ActiveRecord.adapter.insert("active_storage_blobs", {
            "key" => key,
            "filename" => fname,
            "content_type" => ctype,
            "metadata" => metadata.to_json,
            "service_name" => "local",
            "byte_size" => bytes.bytesize,
            "checksum" => checksum,
            "created_at" => ActiveSupport.db_now,
          })
        rescue StandardError
          unless existed_before
            begin
              service.delete(key)
            rescue StandardError
              nil
            end
          end
          raise
        end
        Blob.new(id, key, fname, ctype, bytes.bytesize, metadata, checksum)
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
        Blob.new(0, key, fname, ctype, data.bytesize, meta, checksum)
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

      # CRuby override of `Blob.from_io_hash` supporting `metadata:` and
      # `identify:` options in addition to `io:`, `filename:`, and `content_type:`.
      def from_io_hash(value)
        value.each_key do |key|
          name = key.to_s
          return nil unless name == "io" || name == "filename" || name == "content_type" || name == "metadata" || name == "identify"
        end
        io = value[:io]
        io = value["io"] if io.nil?
        raw_name = value[:filename]
        raw_name = value["filename"] if raw_name.nil?
        return nil if io.nil? || raw_name.nil?
        filename = raw_name.to_s
        raw_type = value[:content_type]
        raw_type = value["content_type"] if raw_type.nil?
        identify = value.key?(:identify) ? value[:identify] : (value.key?("identify") ? value["identify"] : true)
        data = io.is_a?(String) ? io : io.read.to_s
        content_type = if identify == false
          raw_type.nil? ? ActiveStorage.content_type_for_filename(filename) : raw_type.to_s
        elsif ActiveStorage.respond_to?(:identify_content_type)
          ActiveStorage.identify_content_type(data, filename, raw_type)
        else
          raw_type.nil? ? ActiveStorage.content_type_for_filename(filename) : raw_type.to_s
        end
        blob = Blob.create_and_upload!(data, filename, content_type)
        raw_meta = value[:metadata]
        raw_meta = value["metadata"] if raw_meta.nil?
        if raw_meta.is_a?(Hash) && !raw_meta.empty?
          merged = blob.metadata.to_h
          raw_meta.each { |k, v| merged[k.to_s] = v }
          meta = BlobMetadata.from_hash(merged)
          ActiveRecord.adapter.update("active_storage_blobs", blob.id, { "metadata" => meta.to_json })
          blob.instance_variable_set(:@metadata, meta)
        end
        blob
      end
    end
    def _assign_blob_update_attrs(attrs)
      return [] unless attrs.is_a?(Hash) && !attrs.empty?
      adapter = ActiveRecord.adapter
      assignments = []
      attrs.each do |k, v|
        col = k.to_s
        raise ArgumentError, "Unknown ActiveStorage::Blob column: #{col}" unless BLOB_COLUMNS.include?(col) && col != "id"
        db_val = if col == "metadata" && !v.is_a?(String)
          if v.nil?
            "{}"
          elsif v.respond_to?(:to_json) && !v.is_a?(Hash)
            v.to_json
          else
            JSON.generate(v)
          end
        else
          v
        end
        assignments << "#{adapter.quote_column_name(col)} = #{adapter.escape_value(db_val)}"
        case col
        when "key" then @key = db_val.to_s
        when "filename" then @filename = db_val.to_s
        when "content_type" then @content_type = db_val&.to_s
        when "byte_size" then @byte_size = db_val.to_i
        when "metadata"
          @metadata = if v.is_a?(BlobMetadata)
            v
          elsif v.is_a?(Hash)
            BlobMetadata.from_hash(v)
          else
            BlobMetadata.parse(db_val.to_s)
          end
        when "checksum" then @checksum = db_val&.to_s
        end
      end
      assignments
    end
    private :_assign_blob_update_attrs

    def update(attrs = {})
      assignments = _assign_blob_update_attrs(attrs)
      return save unless persisted?
      return true if assignments.empty?
      adapter = ActiveRecord.adapter
      sql = "UPDATE active_storage_blobs SET #{assignments.join(", ")} WHERE id = #{adapter.escape_value(@id)}"
      ActiveRecord::Base.connection.execute(sql)
      true
    end

    def update!(attrs = {})
      assignments = _assign_blob_update_attrs(attrs)
      return save! unless persisted?
      return true if assignments.empty?
      adapter = ActiveRecord.adapter
      sql = "UPDATE active_storage_blobs SET #{assignments.join(", ")} WHERE id = #{adapter.escape_value(@id)}"
      ActiveRecord::Base.connection.execute(sql)
      true
    end

    # Rails' `ActiveStorage::Blob#upload_without_unfurling(io)`: writes raw
    # bytes to the storage service for an already-built/saved blob without
    # re-running metadata unfurling.
    def upload_without_unfurling(io)
      io.rewind if io.respond_to?(:rewind)
      data = io.is_a?(String) ? io : io.read.to_s
      if @key.nil? || @key.empty?
        key = Blob.generate_key(@filename, data.bytesize)
        key = SecureRandom.base36(28) if Blob.service.exist?(key)
        @key = key
      end
      Blob.service.upload(@key, StringIO.new(data))
      self
    end

    # Rails' `has_many :attachments` on `ActiveStorage::Blob`: returns a
    # queryable collection over `active_storage_attachments WHERE blob_id = id`
    # so cleanup helpers (`blob.attachments.exists?`, `.count`, `.to_a`) work.
    def attachments
      BlobAttachmentsRelation.new(self)
    end

    def download(&block)
      Blob.service.download(@key, &block)
    end

    # Rails' `ActiveStorage::Blob#open(tmpdir: nil, &block)`: streams the
    # blob's bytes into a Tempfile, rewinds, yields it, and unlinks on exit.
    def open(tmpdir: nil, &block)
      ext = File.extname(filename.to_s)
      base = ["ActiveStorage-#{id}-", ext]
      tmp = tmpdir ? Tempfile.new(base, tmpdir) : Tempfile.new(base)
      tmp.binmode
      tmp.write(download)
      tmp.rewind
      if block_given?
        begin
          yield tmp
        ensure
          tmp.close!
        end
      else
        tmp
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

  class BlobAttachmentsRelation
    include Enumerable

    def initialize(blob)
      @blob = blob
    end

    def exists?
      return false if @blob.id.nil? || @blob.id == 0
      rows = ActiveRecord.adapter.select_rows(
        "SELECT 1 AS one FROM active_storage_attachments WHERE blob_id = " +
        ActiveRecord.adapter.escape_value(@blob.id) + " LIMIT 1"
      )
      !rows.empty?
    end

    def count(*args, &block)
      return to_a.count(*args, &block) if block_given? || !args.empty?
      return 0 if @blob.id.nil? || @blob.id == 0
      rows = ActiveRecord.adapter.select_rows(
        "SELECT COUNT(*) AS c FROM active_storage_attachments WHERE blob_id = " +
        ActiveRecord.adapter.escape_value(@blob.id)
      )
      rows.empty? ? 0 : rows[0]["c"].to_i
    end
    alias size count
    alias length count

    def any?(*args, &block)
      return to_a.any?(*args, &block) if block_given? || !args.empty?
      exists?
    end

    def empty?
      !exists?
    end

    def none?(*args, &block)
      return to_a.none?(*args, &block) if block_given? || !args.empty?
      !exists?
    end

    def to_a
      return [] if @blob.id.nil? || @blob.id == 0
      rows = ActiveRecord.adapter.select_rows(
        "SELECT id FROM active_storage_attachments WHERE blob_id = " +
        ActiveRecord.adapter.escape_value(@blob.id) + " ORDER BY id"
      )
      rows.map { |row| ManyAttachment.new(row["id"].to_i, @blob) }
    end

    def each(&block)
      return to_a.each unless block_given?
      to_a.each(&block)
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
        return @extra[k]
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
    alias_method :include?, :key?

    def fetch(key, *rest, &block)
      return self[key] if key?(key)
      return yield(key) if block
      return rest[0] unless rest.empty?
      raise KeyError, "key not found: #{key.inspect}"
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

  class Attached
    def download(&block)
      blob&.download(&block)
    end
  end

  # Full Enumerable & block/enumerator parity on CRuby for `has_many_attached`
  # and `<attr>_attachments` proxies (e.g. `ActionText::RichText#embeds_attachments`).
  class AttachedMany
    include Enumerable
    # Not the shared runtime's loops on CRuby: Enumerable's keep the blockless Enumerator and `find`'s fallback.
    remove_method :select, :reject, :find, :filter_map

    # For a receiver the compiler could not type: `lower::attached` names `_find_id` where it could.
    def find(*ids, &block)
      return super if block || ids.empty? || ids[0].respond_to?(:call)
      raise NotImplementedError, "find with a list of ids is not supported on has_many_attached" if ids.length > 1 || ids[0].is_a?(Array)
      _find_id(ids[0].to_s)
    end

    NO_ROWS = [].freeze

    # The rows a proxy starts with are never handed out: `attachments` answers `@rows` only once
    # `_preload_rows` replaced them. So every proxy starts with the same empty Array, and a page
    # that preloads the attachments of its rows makes none it throws away.
    def initialize(record_type, record_id, name)
      @record_type = record_type
      @record_id = record_id
      @name = name
      @rows = NO_ROWS
      @rows_loaded = false
    end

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

module ActionText
  module Attachable
    LOCATOR_NAME = "attachable" unless const_defined?(:LOCATOR_NAME)

    # Rails' `ActionText::Attachable.from_attachable_sgid(sgid, options = {})`:
    # resolves a signed attachable SGID to its record (including
    # `ActiveStorage::Blob` and app models via `Attachable.locate`).
    def self.from_attachable_sgid(sgid, options = {})
      token = sgid.to_s
      return nil if token.empty?
      opts = options.is_a?(Hash) ? options.merge(for: LOCATOR_NAME) : { for: LOCATOR_NAME }
      purpose = opts[:for].to_s
      uri = if defined?(GlobalID::Locator) && GlobalID::Locator.respond_to?(:verified_signed_uri)
        GlobalID::Locator.verified_signed_uri(token, purpose)
      else
        ActionText::SignedGlobalId.verified_uri(token)
      end
      return nil if uri.nil? || uri.empty?
      if defined?(GlobalID::Locator) && GlobalID::Locator.respond_to?(:locate)
        gid = defined?(GlobalID) && GlobalID.respond_to?(:parse) ? GlobalID.parse(uri) : nil
        custom_locator = gid && GlobalID::Locator.respond_to?(:find_locator) && !GlobalID::Locator.find_locator(gid.app).nil?
        located = begin
          GlobalID::Locator.locate(uri, opts)
        rescue ActiveRecord::RecordNotFound
          return nil
        rescue NameError => e
          # Not every NameError: one raised inside the model's own finder is the app's bug, not an unknown model.
          raise if e.is_a?(NoMethodError) || !uri.split(%r{[/:]+}).include?(e.name.to_s)
          nil
        end
        return located unless located.nil?
        return nil if custom_locator || opts.key?(:only)
      end
      model_name = ActionText::SignedGlobalId.model_in(uri)
      id = ActionText::SignedGlobalId.id_in(uri)
      return nil if model_name.empty? || id == 0
      return ActiveStorage::Blob.find_by(id: id) if model_name == "ActiveStorage::Blob"
      located = ActionText::Attachable.locate(model_name, id)
      return located unless located.nil?
      klass = begin
        Object.const_get(model_name)
      rescue NameError
        nil
      end
      klass && klass.respond_to?(:find_by) ? klass.find_by(id: id) : nil
    end

    # Rails' `ActionText::Attachable.from_node(node)`: resolves an
    # `<action-text-attachment>` DOM node (Nokogiri or `ActionText::Node`) to
    # its attachable record, falling back to `Attachment#attachable`.
    def self.from_node(node)
      sgid = if node.respond_to?(:[])
        node["sgid"]
      elsif node.respond_to?(:attributes)
        attr = node.attributes["sgid"]
        attr.respond_to?(:value) ? attr.value : attr
      end
      if sgid && !sgid.to_s.empty?
        found = from_attachable_sgid(sgid.to_s)
        return found unless found.nil?
      end
      attrs = if node.respond_to?(:attributes) && node.attributes.is_a?(Hash)
        node.attributes.transform_values { |v| v.respond_to?(:value) ? v.value : v.to_s }
      else
        { "sgid" => sgid.to_s }
      end
      ActionText::Attachment.new(attrs).attachable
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

if defined?(ActiveStorage::Blob) && !ActiveStorage::Blob.singleton_class.method_defined?(:combine_signed_id_purposes, false)
  class ActiveStorage::Blob
    def self.combine_signed_id_purposes(purpose)
      purpose.to_s
    end
  end
end
