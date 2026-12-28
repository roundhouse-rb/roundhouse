# frozen_string_literal: true

# CRuby overlay: ActiveRecord::Base#as_json — the Rails serialization
# default a model's custom `as_json` composes with via `super(only:
# [...])` (lobsters User#as_json does exactly that). Reopens Base so
# instance-method inheritance reaches every model (the find_by!
# precedent in active_record_bang.rb).
#
# Rails' serializable_hash subset: string keys, `only:` narrows the
# attribute list; without `only:` every column attribute serializes
# (public names from the schema, not internal `_raw` storage ivars).
# Date values become ISO date text; other values stay raw here; the
# JsonRender walk (or a custom as_json caller) primitivizes them.
#
# CRuby-only by nature (send/instance_variables reflection) — exactly
# why it lives in the overlay and not runtime/ruby.
module ActiveRecord
  class Base
    def as_json(options = {})
      _own_serializable_json(options) || _serialized_attributes(options.is_a?(Hash) ? options : {}, true)
    end

    # A model with its own `serializable_hash` overrides it (`ingest::own_serializable_hash`).
    def _own_serializable_json(_options)
      nil
    end

    def _json_of(hash)
      hash.as_json
    end

    # Rails' `serializable_hash`: a model's own calls super here (`ingest::own_serializable_hash`).
    def serializable_hash(options = nil)
      if options.nil? || options.empty?
        unserialized = self.class._json_left_out
        return unserialized.empty? ? _serializable_columns : _serializable_columns.reject { |name, _value| unserialized.include?(name.to_sym) }
      end
      _serialized_attributes(options, false)
    end

    # A model whose rows name their class adds that column (`ingest::own_serializable_hash`).
    def self._json_left_out
      _unserialized_columns
    end

    # Each model overrides it with its columns' readers.
    def _serializable_columns
      {}
    end

    # `json`: each value as `as_json` answers it, where `serializable_hash` holds what the reader does.
    def _serialized_attributes(opts, json)
      only_opt = opts.key?(:only) ? opts[:only] : opts["only"]
      except_opt = opts.key?(:except) ? opts[:except] : opts["except"]
      methods_opt = opts.key?(:methods) ? opts[:methods] : opts["methods"]
      include_opt = opts.key?(:include) ? opts[:include] : opts["include"]

      names =
        if !only_opt.nil?
          Array(only_opt).map(&:to_s)
        else
          (self.class.schema_columns + self.class.schema_attribute_api_names).map(&:to_s)
        end
      if only_opt.nil?
        unserialized = self.class._json_left_out
        names -= unserialized.map(&:to_s) unless unserialized.empty?
      end
      # Not both: Rails does not look at `except:` beside an `only:`.
      if only_opt.nil? && !except_opt.nil?
        excluded = Array(except_opt).map(&:to_s)
        names = names.reject { |n| excluded.include?(n) }
      end
      declared = self.class.schema_attribute_api_names.map(&:to_s)
      h = {}
      # A column a partial `select` left out is not among Rails'
      # `attribute_names`, so it gets no key and its reader, which
      # raises MissingAttributeError, is not called.
      unloaded = @__unloaded_columns
      names.each do |n|
        next if unloaded && unloaded.include?(n.to_sym)
        # Rails' serializable_hash reads COLUMN attributes only: a
        # requested name with no column storage behind it (a
        # typed_store accessor like lobsters' homepage, which lives
        # inside the settings YAML) is OMITTED — no key, and the
        # store reader is not consulted (verified against the Rails
        # /hottest dump: the user's settings blob holds a homepage
        # value, the JSON has no homepage key). Column storage = the
        # same-named ivar, or the `_raw` ivar the datetime lowering
        # renames storage to.
        # Not by its ivar for an `attribute` name: its reader sets the ivar on the first read, applying the default.
        next unless declared.include?(n) ||
                    instance_variable_defined?("@#{n}") ||
                    instance_variable_defined?("@#{n}_raw")
        if respond_to?(n)
          value = send(n)
          # Date-only JSON is YYYY-MM-DD. DateTime is a distinct
          # timestamp domain despite being a Ruby subclass of Date.
          # Not the Time itself: Rails' as_json answers each value as JSON reads it, a Time as `xmlschema(3)`.
          h[n] = json ? _as_json_value(value) : value
        end
      end
      unless methods_opt.nil?
        Array(methods_opt).each do |m|
          m_name = m.to_s
          h[m_name] = json ? _as_json_value(send(m)) : send(m) if respond_to?(m)
        end
      end
      unless include_opt.nil?
        _as_json_include_pairs(include_opt).each do |assoc_name, sub_opts|
          next unless respond_to?(assoc_name)
          assoc_val = send(assoc_name)
          h[assoc_name.to_s] = if assoc_val.nil?
            nil
          elsif assoc_val.is_a?(ActiveRecord::Base)
            _serialized_record(assoc_val, sub_opts, json)
          elsif assoc_val.respond_to?(:to_a) && !assoc_val.is_a?(Hash)
            assoc_val.to_a.map { |rec| rec.is_a?(ActiveRecord::Base) ? _serialized_record(rec, sub_opts, json) : rec.respond_to?(:as_json) ? (sub_opts.empty? ? rec.as_json : rec.as_json(sub_opts)) : _as_json_value(rec) }
          elsif assoc_val.respond_to?(:as_json)
            sub_opts.empty? ? assoc_val.as_json : assoc_val.as_json(sub_opts)
          else
            _as_json_value(assoc_val)
          end
        end
      end
      h
    end

    def _serialized_record(record, options, json)
      return options.empty? ? record.serializable_hash : record.serializable_hash(options) unless json
      options.empty? ? record.as_json : record.as_json(options)
    end
    private :_serialized_record

    def _as_json_value(value)
      if value.instance_of?(Date)
        value.iso8601
      elsif value.is_a?(Time)
        ActiveSupport::JSON.time_json(value)
      elsif value.is_a?(BigDecimal)
        ActiveSupport::JSON.jsonable(value)
      else
        value
      end
    end
    private :_as_json_value

    def _as_json_include_pairs(include_opt)
      case include_opt
      when Hash
        include_opt.map { |k, v| [k, v.is_a?(Hash) ? v : {}] }
      when Array
        include_opt.flat_map { |item| _as_json_include_pairs(item) }
      else
        [[include_opt, {}]]
      end
    end
    private :_as_json_include_pairs

    # The shared runtime's super(only:) seam reads raw storage and
    # already handles timestamp JSON. Native Date must instead follow
    # its public reader, including empty-as-absent nonnullable storage.
    alias_method :_as_json_only_without_dates, :_as_json_only
    private :_as_json_only_without_dates

    def _as_json_only(only)
      h = _as_json_only_without_dates(only)
      declared = self.class.schema_attribute_api_names
      only.each do |key|
        name = key.to_s
        # Not an `attribute` name: the shared method already read it through its reader, and a second read may differ.
        next if declared.include?(name.to_sym)
        next unless h.key?(name) && respond_to?(name)
        value = send(name)
        h[name] = value.iso8601 if value.instance_of?(Date)
        h[name] = nil if value.nil?
      end
      h
    end
  end
end
