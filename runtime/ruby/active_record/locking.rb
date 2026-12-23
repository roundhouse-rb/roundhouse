# frozen_string_literal: true
# Optimistic locking, as Rails' ActiveRecord::Locking::Optimistic: the runtime half of
# `lower::model_to_library::adapter_emit::locking`, which gives a model with a `lock_version` its `_lock_column` and
# the `_adapter_*_row` writes below, each with `lock_version = @__lock_was` in its WHERE.
module ActiveRecord
  class Base
    # The column the model locks on, or "" where it doesn't. The lowering overrides it.
    def self._lock_column
      ""
    end

    # Every other write of the row moves the version too, so a record read before it is stale.
    def self._lock_bump_sql
      name = ActiveRecord.adapter.quote_column_name(_lock_column)
      "#{name} = COALESCE(#{name}, 0) + 1"
    end

    def _adapter_update_row
    end

    def _adapter_touch_row
    end

    def _adapter_delete_row
    end

    def _adapter_update_locked
      return nil if _columns_to_write.empty?
      # Not for `update_columns`, whose WHERE has the version but which neither moves it nor raises, as in Rails.
      if _writes_named_columns?
        _adapter_update_row
        @__lock_missed = ActiveRecord.adapter.changes == 0
      else
        _move_lock("update") { _adapter_update_row }
      end
      nil
    end

    def _adapter_touch_locked
      return nil unless self.class.schema_columns.include?(:updated_at)
      _move_lock("touch") { _adapter_touch_row }
      # A touch leaves the other pending changes pending, but not the version it wrote.
      clear_attribute_change(self.class._lock_column)
      nil
    end

    # The version a direct write compares: the record's before the call assigns its own columns.
    def _note_lock
      @__lock_was = _held_lock
      @__lock_missed = false
    end

    # What `update_column` and `update_columns` answer: false where the version had moved, as in Rails.
    def _direct_write_landed?
      @__lock_missed ? false : true
    end

    # `delete`: the version is in the WHERE, and a row it misses is no error, as in Rails.
    def _delete_row_at_lock
      @__lock_was = _held_lock
      _adapter_delete_row
    end

    def _adapter_delete_locked
      _delete_row_at_lock
      raise StaleObjectError.new(self, "destroy") if ActiveRecord.adapter.changes == 0
      nil
    end

    # The version as the record holds it, which an assignment (a form's hidden field) may have changed: that one is
    # what Rails compares. Put back when the write fails, so the record can be reloaded and tried again.
    def _move_lock(action)
      column = self.class._lock_column
      was = _held_lock
      @__lock_was = was
      # Or a stale version assigned alone, one below the saved, would come back to it and leave nothing to write.
      attribute_will_change!(column)
      _hold_lock((was.nil? ? 0 : was) + 1)
      moved = false
      begin
        yield
        raise StaleObjectError.new(self, action) if ActiveRecord.adapter.changes == 0
        moved = true
      ensure
        unless moved
          _hold_lock(was)
          _forget_forced_change(column)
        end
      end
      nil
    end

    def _held_lock
      self[self.class._lock_column.to_sym]
    end

    def _hold_lock(value)
      self[self.class._lock_column.to_sym] = value
      nil
    end
  end
end
