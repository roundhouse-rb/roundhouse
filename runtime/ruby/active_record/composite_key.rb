# frozen_string_literal: true
# `self.primary_key = [:user_id, :team_id]`: the runtime half of `lower::composite_key`, shipped only for an app that has
# such a model. It answers the relation's key methods for a key of several columns, and for one of a single column as before.
module ActiveRecord
  class Base
    # The columns of the key. A model with a composite key overrides it.
    def self._key_columns
      [primary_key.to_s]
    end

    # What an `insert_all` returns: the table's own primary key, which is not the model's when the table has none.
    def self._returned_key_columns
      [primary_key.to_s]
    end

    def self._key_condition_sql(id)
      # Not the marked text: this one goes to the database as it is (`_lock_row`).
      return Relation.inline_sql(all.key_condition(id)) if composite_primary_key?
      "#{ActiveRecord.adapter.quote_column_name(primary_key.to_s)} = #{ActiveRecord.adapter.escape_value(_cast_primary_key(id))}"
    end
  end

  class Relation
    def key_sql
      return "#{key_table}.#{key_model.primary_key}" unless key_model.composite_primary_key?
      quoted_key_columns.join(", ")
    end

    def key_order(direction)
      return "#{key_table}.#{key_model.primary_key} #{direction}" unless key_model.composite_primary_key?
      quoted_key_columns.map { |column| "#{column} #{direction}" }.join(", ")
    end

    def quoted_key_columns
      table = quoted_table
      key_model._quoted_names(key_model._key_columns).map { |name| "#{table}.#{name}" }
    end

    # Only the first column goes the other way: Rails' batches take one direction for each column, `:asc` where none is given.
    def key_order_hash(direction)
      return { key_model.primary_key.to_s.to_sym => direction } unless key_model.composite_primary_key?
      order = {}
      key_model._key_columns.each { |name| order[name.to_sym] = order.empty? ? direction : :asc }
      order
    end

    # Not `one_row`: the rows of a table without the key as its own lie in the order they were written.
    def first_row
      key_model.composite_primary_key? && unordered? ? ordered_spawn.one_row : one_row
    end

    def first_rows(count)
      rel = key_model.composite_primary_key? && unordered? ? ordered_spawn : unloaded_spawn
      rel.limit!(count)
      rel.to_a
    end

    def key_condition(key)
      return column_predicate(key_model.primary_key.to_s, key) unless key_model.composite_primary_key?
      return composite_condition([key._primary_key_value]) if key.is_a?(Base)
      return composite_condition(ids_of(key.to_a)) if key.is_a?(Relation)
      raise ArgumentError, "Expected corresponding value for #{key_model.primary_key.inspect} to be an Array" unless key.is_a?(Array)
      return composite_condition(key.map { |one| one._primary_key_value }) if key[0].is_a?(Base)
      composite_condition(key[0].is_a?(Array) ? key : [key])
    end

    def key_list_condition(keys)
      return composite_condition(keys) if key_model.composite_primary_key?
      # Not `keys.map { … }`: Spinel takes the adapter's String for another kind in one of the blocks it compiles.
      quoted = []
      i = 0
      while i < keys.length
        quoted << ActiveRecord.adapter.escape_value(keys[i]).to_s
        i += 1
      end
      "#{key_sql} IN (#{quoted.join(", ")})"
    end

    def composite_condition(keys)
      return "1=0" if keys.empty?
      names = key_model._key_columns
      rows = keys.map do |key|
        raise ArgumentError, "Expected corresponding value for #{key_model.primary_key.inspect} to be an Array" unless key.is_a?(Array)
        parts = []
        names.each_with_index { |name, i| parts << column_predicate(name, key[i]) }
        "(#{parts.join(" AND ")})"
      end
      rows.length == 1 ? rows[0] : "(#{rows.join(" OR ")})"
    end

    def where_keys(key)
      return where({ key_model.primary_key.to_s.to_sym => key }) unless key_model.composite_primary_key?
      unloaded_spawn.push_where(key_condition(key))
    end

    # The other rows, for a uniqueness check: by the key the database has, whatever the record was given since.
    def excluding_row(record)
      return self if record.new_record?
      held = key_model._key_columns.map { |name| record.attribute_in_database(name) }
      # Not a bare NOT: over another row's NULL part it is NULL, and that row would be left out too.
      unloaded_spawn.push_where("NOT COALESCE(#{composite_condition([held])}, FALSE)")
    end

    # Not `exists?(key)`, which reads a list as a statement and its values.
    def key_exists?(key)
      key_model.composite_primary_key? ? where_keys(key).exists? : exists?(key)
    end

    # One key of several columns is listed as its values, as Rails words it.
    def listed_keys(ids)
      shown = ids.length == 1 && ids[0].is_a?(Array) ? ids[0] : ids
      shown.map { |one| one.inspect }.join(", ")
    end

    def key_names_sql
      return key_model.primary_key.to_s unless key_model.composite_primary_key?
      key_model._quoted_columns(key_model._key_columns)
    end

    def key_row_sql
      key_model.composite_primary_key? ? "(#{key_names_sql})" : key_model.primary_key.to_s
    end

    def windowed_key_sql
      key_model.composite_primary_key? ? key_sql : "#{key_sql} AS #{key_names_sql}"
    end

    def ids
      return key_values unless key_model.composite_primary_key?
      return [] if null_relation?
      return ids_of(loaded_records) if loaded?
      selected = []
      quoted_key_columns.each_with_index { |column, i| selected << "#{column} AS v#{i}" }
      rows = ActiveRecord.adapter.select_rows(reselect(selected.join(", ")).bound_sql)
      rows.map do |row|
        key = []
        selected.each_with_index { |_column, i| key << row["v#{i}"] }
        key_model._cast_primary_key(key)
      end
    end

    # `find([1, 2])` is one record and `find([[1, 2], [3, 4]])` a list of them.
    def find_primary_key(id)
      return find_single_key(id) unless key_model.composite_primary_key?
      wanted = key_model.primary_key
      raise RecordNotFound.new("Couldn't find #{key_model.name} without an ID", key_model.name, wanted) if id.nil?
      return [] if id.is_a?(Array) && id.empty?
      many = id.is_a?(Array) && id[0].is_a?(Array)
      width = key_model._key_columns.length
      keys = many ? id : [id]
      keys.each do |key|
        next if key.is_a?(Array) && key.length >= width
        raise ArgumentError, "Expected corresponding value for #{wanted.inspect} to be an Array" if many
        given = key.is_a?(Array) ? key[0] : key
        raise RecordNotFound.new("Couldn't find #{key_model.name} with '#{wanted}'=#{given.inspect}", key_model.name, wanted, given)
      end
      found = find_ids(keys.map { |key| key.first(width) })
      return found if many
      # Not nil: a `limit(0)` leaves `find_ids` nothing to look for.
      if found.empty?
        raise RecordNotFound.new("Couldn't find all #{Inflector.pluralize_word(key_model.name, 2)} with '#{wanted}': (#{listed_keys(keys)}) (found 0 results, but was looking for 1).", key_model.name, wanted, id)
      end
      found[0]
    end
  end
end
