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
      names =
        if options && options[:only]
          options[:only].map { |n| n.to_s }
        else
          (self.class.schema_columns + self.class.schema_attribute_api_names).map { |n| n.to_s }
        end
      declared = self.class.schema_attribute_api_names.map { |n| n.to_s }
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
          h[n] = value.instance_of?(Date) ? value.iso8601 : (value.is_a?(Time) ? ActiveSupport::JSON.time_json(value) : value)
        end
      end
      h
    end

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
