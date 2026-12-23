# frozen_string_literal: true
# The activerecord-import gem (2.x): `Model.import` / `import!`, which it also names `bulk_import` / `bulk_import!`, one
# INSERT for many records, hashes or rows. Not Active Record's own bulk writes (`insert_all`, `upsert_all`), which are
# in active_record/connection.rb and share nothing with it but the escapes. Shipped only for an app that locks the gem
# and calls it (`project::apply_gem_runtime_demand`).
#
# No save, create or commit callback runs. Validation (on unless `validate: false`) runs the validation callbacks, skips
# uniqueness, and reads a required `belongs_to` off its key alone. PostgreSQL answers the ids and marks each record
# saved; SQLite does neither. Options beyond those named below are reported at compile time
# (`lower::activerecord_import`).
module ActiveRecord
  module Import
    class MissingColumnError < StandardError
      def initialize(name, index)
        super("Missing column for value <#{name}> at index #{index}")
      end
    end

    class Result
      attr_reader :failed_instances, :num_inserts, :ids, :results, :affected_rows

      def initialize(failed_instances, num_inserts, ids)
        @failed_instances = failed_instances
        @num_inserts = num_inserts
        @ids = ids
        @results = []
        @affected_rows = nil
      end
    end

    # The gem's own cap on the rows of one SQLite INSERT.
    SQLITE_ROWS = 500
  end

  class Base
    def self.bulk_import(columns_or_rows, rows = nil, validate: true, validate_uniqueness: false, raise_error: false, all_or_none: false, timestamps: true, batch_size: nil, on_duplicate_key_update: nil, on_duplicate_key_ignore: nil, ignore: nil)
      raise ArgumentError, "Invalid arguments!" unless columns_or_rows.is_a?(Array)
      given = rows.nil? ? columns_or_rows : rows
      return Import::Result.new([], 0, []) if given.empty?
      first = given[0]
      listed = rows.nil? ? nil : columns_or_rows.map { |c| c.to_s }
      from_records = first.is_a?(ActiveRecord::Base)
      if from_records
        names = listed.nil? ? _import_columns : listed
        # Not the uuid column: left out, the database fills it.
        names = names.reject { |c| c == primary_key.to_s } if first.id.nil? && _import_uuid_key?
      else
        raise ArgumentError, "Invalid arguments!" if listed.nil? && !first.is_a?(Hash)
        unless first.is_a?(Hash) || first.is_a?(Array)
          raise ArgumentError, "Last argument should be a two dimensional array '[[]]'. First element in array was a #{first.class}"
        end
        names = listed.nil? ? first.keys.map { |k| k.to_s } : listed
        _check_import_columns(names)
        given.each { |row| _check_import_row(row, names, !listed.nil?) }
      end

      stamps = []
      if timestamps && record_timestamps
        stamps = [:created_at, :created_on, :updated_at, :updated_on].select { |c| schema_columns.include?(c) }.map { |c| c.to_s }
      end
      now = ActiveSupport.db_now
      failed = []
      written = []
      tuples = []
      keys = names
      names = names.map { |c| _resolve_attribute_alias(c) }
      # Not for whole records, which name every column already.
      implied = from_records && listed.nil? ? [] : _import_implied_columns.reject { |c| names.include?(c) }
      stamped = stamps.reject { |c| names.include?(c) || implied.include?(c) }
      # The scope's and the class's own values, not the record's, as the gem adds them.
      defaults = implied.empty? ? "" : _import_implied_sql(implied, stamps, now)
      tail = defaults + stamped.map { |c| ",#{_import_stamp_sql(c, now)}" }.join
      all_names = names + implied + stamped
      given.each do |row|
        record = from_records ? row : (validate ? _import_record(row, keys) : nil)
        record._load_import_keys if from_records && Db.adapter_name == "postgresql"
        if validate && !record._valid_for_import?(validate_uniqueness)
          raise RecordInvalid, record if raise_error
          failed << record
        else
          written << record if from_records
          # A record as the validation's callbacks leave it, a row as given.
          values = from_records ? _import_record_values(record, names, stamps, now) : _import_row_values(row, keys, names, stamps, now)
          tuples << "(#{values.join(",")}#{tail})"
        end
      end

      _check_import_columns(names)
      count = 0
      ids = []
      unless tuples.empty? || (all_or_none && !failed.empty?)
        columns = all_names.map { |c| "\"#{c}\"" }.join(",")
        conflict = _import_conflict_sql(on_duplicate_key_update, on_duplicate_key_ignore || ignore, names, stamps)
        head = "INSERT INTO #{table_name} (#{columns}) VALUES "
        size = batch_size.nil? ? tuples.length : batch_size.to_i
        tuples.each_slice(size) do |batch|
          count += _import_batch(head, batch, conflict, ids)
        end
      end
      _mark_imported(written, ids, stamps, now) if from_records && Db.adapter_name == "postgresql"
      Import::Result.new(failed, count, ids)
    end

    # The gem forces both `validate` and `raise_error`, whatever was given.
    def self.bulk_import!(columns_or_rows, rows = nil, validate: true, validate_uniqueness: false, raise_error: true, all_or_none: false, timestamps: true, batch_size: nil, on_duplicate_key_update: nil, on_duplicate_key_ignore: nil, ignore: nil)
      bulk_import(columns_or_rows, rows, validate: true, validate_uniqueness: validate_uniqueness, raise_error: true, all_or_none: all_or_none, timestamps: timestamps, batch_size: batch_size, on_duplicate_key_update: on_duplicate_key_update, on_duplicate_key_ignore: on_duplicate_key_ignore, ignore: ignore)
    end

    # Not the other way round: a model's own `import` is often written over `bulk_import`.
    def self.import(columns_or_rows, rows = nil, validate: true, validate_uniqueness: false, raise_error: false, all_or_none: false, timestamps: true, batch_size: nil, on_duplicate_key_update: nil, on_duplicate_key_ignore: nil, ignore: nil)
      bulk_import(columns_or_rows, rows, validate: validate, validate_uniqueness: validate_uniqueness, raise_error: raise_error, all_or_none: all_or_none, timestamps: timestamps, batch_size: batch_size, on_duplicate_key_update: on_duplicate_key_update, on_duplicate_key_ignore: on_duplicate_key_ignore, ignore: ignore)
    end

    def self.import!(columns_or_rows, rows = nil, validate: true, validate_uniqueness: false, raise_error: true, all_or_none: false, timestamps: true, batch_size: nil, on_duplicate_key_update: nil, on_duplicate_key_ignore: nil, ignore: nil)
      bulk_import!(columns_or_rows, rows, validate: true, validate_uniqueness: validate_uniqueness, raise_error: true, all_or_none: all_or_none, timestamps: timestamps, batch_size: batch_size, on_duplicate_key_update: on_duplicate_key_update, on_duplicate_key_ignore: on_duplicate_key_ignore, ignore: ignore)
    end

    # The columns an INSERT may name: the table's, less the generated ones. The lowering overrides it.
    def self._import_columns
      raise NotImplementedError, "#{name}._import_columns must be overridden"
    end

    # Columns a write fills though nobody named them: an STI subclass's `type` and what the `default_scope` sets.
    def self._import_implied_columns
      scoped = _import_scope_columns
      _sti_type_names.empty? || scoped.include?("type") ? scoped : scoped + ["type"]
    end

    # The columns the model's `default_scope` gives a value. The lowering overrides it.
    def self._import_scope_columns
      []
    end

    def self._import_scope_values
      []
    end

    # The columns only the model can encode: a coder of the app's own, encryption. The lowering overrides it.
    def self._import_coded_columns
      []
    end

    # These alone go through a record, whose writer has the coder and the key.
    def self._import_coded_sql(column, value)
      attrs = {}
      attrs[column.to_sym] = value
      record = new(attrs)
      record._settle_held_columns
      record._import_value_sql(column)
    end

    def self._import_uuid_key?
      schema_column_types[primary_key.to_sym] == :uuid
    end

    def self._check_import_columns(names)
      known = schema_columns
      names.each_with_index do |c, i|
        raise Import::MissingColumnError.new(c, i) unless known.include?(_resolve_attribute_alias(c).to_sym)
      end
    end

    def self._check_import_row(row, names, extra_keys)
      if row.is_a?(Hash)
        given = row.keys.map { |k| k.to_s }
        missing = names.reject { |c| given.include?(c) }
        extra = extra_keys ? [] : given.reject { |k| names.include?(k) }
        raise ArgumentError, _import_mismatch(names, extra, missing, extra_keys) unless missing.empty? && extra.empty?
      elsif row.length > names.length
        raise ArgumentError, "Number of values (#{row.length}) exceeds number of columns (#{names.length})"
      end
    end

    # One given Hash or Array as a record to validate, its values there before `after_initialize` runs.
    def self._import_record(row, names)
      attrs = {}
      _import_given(row, names).each_with_index { |value, i| attrs[names[i].to_sym] = value }
      new(attrs)
    end

    # The row's values in the columns' order.
    def self._import_given(row, names)
      return names.each_with_index.map { |_c, i| row[i] } unless row.is_a?(Hash)
      given = {}
      row.each { |k, v| given[k.to_s] = v }
      names.map { |c| given[c] }
    end

    def self._import_mismatch(names, extra, missing, extra_keys)
      required = names.map { |c| c.to_sym }.inspect
      absent = missing.map { |c| c.to_sym }.inspect
      if extra_keys
        return "Hash key mismatch.\n\nWhen importing an array of hashes with provided columns_names, each hash must contain keys for all column_names.\n\nRequired keys: #{required}\nMissing keys: #{absent}\n"
      end
      "Hash key mismatch.\n\nWhen importing an array of hashes, all hashes must have the same keys.\nIf you have records that are missing some values, we recommend you either set default values\nfor the missing keys or group these records into batches by key set before importing.\n\nRequired keys: #{required}\nExtra keys: #{extra.map { |c| c.to_sym }.inspect}\nMissing keys: #{absent}\n"
    end

    def self._import_record_values(record, names, stamps, now)
      record._settle_held_columns
      names.map do |c|
        sql = stamps.include?(c) && record._import_restamps?(c) ? "NULL" : record._import_value_sql(c)
        _import_filled_sql(c, sql, stamps, now)
      end
    end

    def self._import_row_values(row, keys, names, stamps, now)
      values = _import_given(row, keys)
      names.each_with_index.map { |c, i| _import_filled_sql(c, _import_given_sql(c, values[i]), stamps, now) }
    end

    # What a NULL stands for: the key's default, the time a timestamp was not given.
    def self._import_filled_sql(column, sql, stamps, now)
      return sql unless sql == "NULL"
      return _import_stamp_sql(column, now) if stamps.include?(column)
      column == primary_key.to_s ? _import_key_sql : sql
    end

    # A given value as the column's type stores it, by the casts of the other bulk writes.
    def self._import_given_sql(column, value)
      return _import_coded_sql(column, value) if _import_coded_columns.include?(column)
      return "NULL" if value.nil?
      name = column.to_sym
      # Not `_written_sql`, which takes a text enum's String for the stored value: here it may be the label.
      return ActiveRecord.adapter.escape_value(_enum_where_value(column, value)) if schema_enum_columns.include?(name)
      type = schema_column_types[name]
      json = type == :json || type == :jsonb || schema_json_coder_columns.include?(name)
      return ActiveRecord.adapter.escape_value(JSON.generate(value)) if json
      _written_sql(name, value.is_a?(Symbol) ? value.to_s : value)
    end

    # Not read off a new record, whose `after_initialize` would run with nothing assigned.
    def self._import_implied_sql(implied, stamps, now)
      written = +""
      implied.each { |c| written << "," << _import_filled_sql(c, _import_class_sql(c), stamps, now) }
      written
    end

    def self._import_class_sql(column)
      at = _import_scope_columns.index(column)
      return _import_given_sql(column, _import_scope_values[at]) unless at.nil?
      _import_given_sql("type", name.to_s)
    end

    # Not NULL on PostgreSQL, which takes it as the value; `DEFAULT` is the sequence's next.
    def self._import_key_sql
      return "DEFAULT" if Db.adapter_name == "postgresql"
      _import_uuid_key? ? ActiveRecord.adapter.escape_value(SecureRandom.uuid) : "NULL"
    end

    def self._import_stamp_sql(column, now)
      ActiveRecord.adapter.escape_value(schema_column_types[column.to_sym] == :date ? now[0, 10] : now)
    end

    def self._import_batch(head, batch, conflict, ids)
      if Db.adapter_name == "postgresql"
        key = primary_key.to_s
        sql = "#{head}#{batch.join(",")}#{conflict}"
        if key == ""
          ActiveRecord.adapter.execute_ddl(sql)
        else
          integer = schema_column_types[key.to_sym] == :integer
          _returned_rows("#{sql} RETURNING \"#{key}\"").each { |row| ids << (integer ? row[key].to_i : row[key]) }
        end
        return 1
      end
      count = 0
      transaction(requires_new: true) do
        batch.each_slice(Import::SQLITE_ROWS) do |part|
          ActiveRecord.adapter.execute_ddl("#{head}#{part.join(",")}#{conflict}")
          count += 1
        end
      end
      count
    end

    # `names` are the columns before the timestamps are added: what `:all` updates.
    def self._import_conflict_sql(update, ignore, names, stamps)
      if update.nil? || update == false || update == true
        return "" if ignore.nil? || ignore == false
        return " ON CONFLICT #{ignore.is_a?(Hash) ? _import_conflict_target(ignore) : ""}DO NOTHING"
      end
      columns = update
      target = ""
      condition = ""
      if update.is_a?(Hash)
        columns = update[:columns]
        target = _import_conflict_target(update)
        condition = update[:condition].to_s
      end
      if columns.is_a?(String)
        sets = [columns]
      else
        sets = _import_conflict_sets(columns, names, stamps)
      end
      return " ON CONFLICT #{target}DO NOTHING" if sets.empty?
      target = "(#{primary_key}) " if target == ""
      lock = _lock_column
      sets << "\"#{lock}\"=#{table_name}.\"#{lock}\"+1" unless columns.is_a?(String) || lock == ""
      where = condition == "" ? "" : " WHERE #{condition}"
      " ON CONFLICT #{target}DO UPDATE SET #{sets.join(",")}#{where}"
    end

    # `updated_at` is always among them, unless the timestamps are off.
    def self._import_conflict_sets(columns, names, stamps)
      pairs = {}
      if columns == :all
        names.each { |c| pairs[c] = c unless c == primary_key.to_s }
      elsif columns.is_a?(Hash)
        columns.each { |to, from| pairs[to.to_s] = from.to_s }
      elsif columns.is_a?(Array)
        columns.each { |c| pairs[c.to_s] = c.to_s }
      elsif !columns.nil?
        raise ArgumentError, "Expected :columns to be an Array or Hash"
      end
      ["updated_at", "updated_on"].each { |c| pairs[c] = c if stamps.include?(c) }
      sets = []
      pairs.each { |to, from| sets << "\"#{_resolve_attribute_alias(to)}\"=EXCLUDED.\"#{_resolve_attribute_alias(from)}\"" }
      sets
    end

    def self._import_conflict_target(given)
      constraint = given[:constraint_name].to_s
      return "ON CONSTRAINT #{constraint} " if constraint != "" && Db.adapter_name == "postgresql"
      target = given[:conflict_target]
      columns = target.is_a?(Array) ? target.map { |c| c.to_s }.reject { |c| c == "" } : [target.to_s]
      return "" if columns.empty? || columns[0] == ""
      predicate = given[:index_predicate].to_s
      "(#{columns.join(", ")}) #{predicate == "" ? "" : "WHERE #{predicate} "}"
    end

    # Not only the records an id came back for: the gem marks every one it wrote, matching ids by count.
    def self._mark_imported(records, ids, stamps, now)
      if records.length == ids.length
        records.each_with_index do |record, i|
          record.id = ids[i]
          stamps.each { |c| record[c.to_sym] = now if record[c.to_sym].nil? }
        end
      end
      records.each do |record|
        record.changes_applied
        record.mark_persisted! unless record.destroyed?
      end
    end

    # What the generated `validate` asks before a uniqueness query and a required `belongs_to`'s.
    def _import_validating?
      @__import_validating ? true : false
    end

    def _import_skips_uniqueness?
      @__import_skips_uniqueness ? true : false
    end

    # Not `valid?`: a `before_validation` that aborts leaves no error, and the gem then writes the record.
    def _valid_for_import?(validate_uniqueness)
      @errors = []
      @error_details = []
      return true if _halted_by_abort { before_validation }
      begin
        @__import_validating = true
        @__import_skips_uniqueness = !validate_uniqueness
        validate
      ensure
        @__import_validating = false
        @__import_skips_uniqueness = false
      end
      after_validation
      @errors.empty?
    end

    # A loaded record whose own `updated_at` nobody set is stamped now, not written back.
    def _import_restamps?(column)
      persisted? && (column == "updated_at" || column == "updated_on") && !changes_to_save.key?(column)
    end

    # The value the record's save would write for `column`, as SQL. The lowering overrides it.
    def _import_value_sql(column)
      raise NotImplementedError, "#{self.class.name}#_import_value_sql must be overridden"
    end

    # A parent saved after it was assigned gives its key now. The lowering overrides it for a model with a `belongs_to`.
    def _load_import_keys
    end
  end
end
