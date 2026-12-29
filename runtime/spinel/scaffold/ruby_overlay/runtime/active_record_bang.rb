# frozen_string_literal: true
# CRuby-only ActiveRecord::Base extensions: `find_by!`, record equality, `sanitize_sql` in pieces,
# error lists made on first read.
#
# Lives on the CRuby overlay, not shared runtime/ruby/active_record/base.rb:
# the shared Base transpiles method-by-method into every target's model
# modules, and the strict targets don't carry a generic `find_by/1` for it
# to call (elixir CI: `undefined function find_by/1` in every model).
# Class-method inheritance makes this reach every model on CRuby. When
# lobsters comes up on another target, that target grows its own variant.
module ActiveModel
  class ForbiddenAttributesError < StandardError
  end unless const_defined?(:ForbiddenAttributesError, false)
end

module ActiveRecord
  class Base
    EMPTY_SCHEMA_SYMBOLS = [].freeze
    EMPTY_SCHEMA_HASH = {}.freeze
    RH_BATCH_PEERS_MAX = 512
    RH_PEER_PINS_MAX = 256
    RH_SINGLE_ALIAS_IVARS = true
    RH_PEER_MISS = Object.new.freeze

    def _rh_set_batch_peers(peers)
      if peers.nil?
        pm = ::Fiber[:__rh_peer_map]
        pm.delete(self) unless pm.nil?
      else
        (::Fiber[:__rh_peer_map] ||= ::ObjectSpace::WeakMap.new)[self] = peers
        unless ::Fiber[:rh_qcache].nil?
          pins = (::Fiber[:__rh_peer_pins] ||= [])
          pins << peers if pins.length < RH_PEER_PINS_MAX && !pins.last.equal?(peers)
        end
      end
    end

    def _rh_batch_peers
      pm = ::Fiber[:__rh_peer_map]
      pm.nil? ? nil : pm[self]
    end

    def _rh_peer_detached_copy(seen = nil)
      seen ||= {}.compare_by_identity
      return seen[self] if seen.key?(self)
      copy = self.class.allocate
      seen[self] = copy
      instance_variables.each do |iv|
        v = instance_variable_get(iv)
        copy.instance_variable_set(iv, ActiveRecord::Base._rh_deep_dup_peer_val(v, seen))
      end
      copy
    end

    def self._rh_deep_dup_peer_val(v, seen)
      if v.is_a?(::String)
        v.frozen? ? v : v.dup
      elsif v.is_a?(::Array)
        return seen[v] if seen.key?(v)
        out = ::Array.new(v.length)
        seen[v] = out
        i = 0
        while i < v.length
          out[i] = _rh_deep_dup_peer_val(v[i], seen)
          i += 1
        end
        out
      elsif v.is_a?(::Hash)
        return seen[v] if seen.key?(v)
        h = v.dup
        h.clear
        seen[v] = h
        v.each { |hk, hv| h[hk] = _rh_deep_dup_peer_val(hv, seen) }
        h
      elsif v.is_a?(::ActiveRecord::Base)
        v._rh_peer_detached_copy(seen)
      else
        v
      end
    end

    def self._rh_detach_peer_value(val)
      if val.is_a?(::ActiveRecord::Base)
        val._rh_peer_detached_copy
      elsif val.is_a?(::Array)
        seen = {}.compare_by_identity
        val.map { |el| el.is_a?(::ActiveRecord::Base) ? el._rh_peer_detached_copy(seen) : el }
      else
        val
      end
    end

    def _rh_clear_destroyed_associations
      _rh_set_batch_peers(nil)
      ac = ::Fiber[:__rh_assoc_cache]
      ac.delete(self) unless ac.nil?
      instance_variables.each do |iv|
        s = iv.name
        next unless s.end_with?("_loaded") && s.start_with?("@")
        next unless instance_variable_get(iv)
        base = s.byteslice(1, s.bytesize - 8)
        cache_iv = :"@#{base}_cache"
        cached = instance_variable_defined?(cache_iv) ? instance_variable_get(cache_iv) : nil
        if cached.is_a?(::Array) || (cached.is_a?(::ActiveRecord::Base) && cached.destroyed?)
          instance_variable_set(iv, false)
          instance_variable_set(cache_iv, nil) if instance_variable_defined?(cache_iv)
          held_iv = :"@__held_#{base}"
          instance_variable_set(held_iv, nil) if instance_variable_defined?(held_iv)
          nil_iv = :"@#{base}_nil_wgen"
          instance_variable_set(nil_iv, nil) if instance_variable_defined?(nil_iv)
        end
      end
      nil
    end

    def self._rh_peer_batch_lookup(rec, assoc, key, owner_key_col = nil)
      return RH_PEER_MISS unless defined?(::Db) && ::Db.respond_to?(:write_generation)
      return RH_PEER_MISS unless ::Db.respond_to?(:query_cache_enabled?) && ::Db.query_cache_enabled?
      return RH_PEER_MISS if ::Db.respond_to?(:_current_scopes) && !::Db._current_scopes.nil?
      # Primary write_generation / snapshot_token / data_version do not track
      # secondary DB pools; bypass peer batching when a non-primary pool is active.
      return RH_PEER_MISS if ::Db.respond_to?(:active_db_pool) && !::Db.active_db_pool.nil?
      return RH_PEER_MISS if respond_to?(:_rh_active_secondary_pool) && !_rh_active_secondary_pool.nil?
      return RH_PEER_MISS if rec.destroyed?
      pm = ::Fiber[:__rh_peer_map]
      return RH_PEER_MISS if pm.nil?
      peers = pm[rec]
      return RH_PEER_MISS if peers.nil?
      wgen = ::Db.write_generation
      snap_tok = ::Db.respond_to?(:read_snapshot_token) ? ::Db.read_snapshot_token : nil
      dv = nil
      dv_conn = nil
      if snap_tok.nil?
        dv = ::Db.respond_to?(:current_data_version) ? ::Db.current_data_version : nil
        dv_conn = ::Db.respond_to?(:current_dbh) ? ::Db.current_dbh : nil
      end
      cache_valid = Fiber[:__rh_peer_batches_wgen] == wgen &&
                    (snap_tok ? (Fiber[:__rh_peer_batches_snap] == snap_tok) : (Fiber[:__rh_peer_batches_snap].nil? && Fiber[:__rh_peer_batches_dv] == dv && Fiber[:__rh_peer_batches_conn].equal?(dv_conn)))
      if cache_valid
        batches = Fiber[:__rh_peer_batches]
        if !batches.nil? && (pmap = batches[peers]) && (amap = pmap[assoc])
          return amap.key?(key) ? amap.delete(key) : RH_PEER_MISS
        end
        shared_batches = Fiber[:__rh_peer_shared_batches]
        if !shared_batches.nil? && (spmap = shared_batches[peers]) && (entry = spmap[assoc])
          amap = entry[0]
          return RH_PEER_MISS unless amap.key?(key)
          shared_keys = entry[1]
          if shared_keys.nil? || shared_keys.key?(key)
            val = amap[key]
            return val.nil? ? nil : _rh_detach_peer_value(val)
          else
            return amap.delete(key)
          end
        end
      end
      return RH_PEER_MISS unless peers.is_a?(::Array)
      n = peers.length
      return RH_PEER_MISS if n < 2 || n > RH_BATCH_PEERS_MAX
      return RH_PEER_MISS if rec.new_record?
      batch_m = :"_preload_batch_#{assoc}"
      return RH_PEER_MISS unless respond_to?(batch_m)
      loaded_iv = :"@#{assoc}_loaded"
      key_sym = nil
      key_iv = nil
      key_bit = nil
      key_str = nil
      unless owner_key_col.nil?
        key_sym = owner_key_col.is_a?(::Symbol) ? owner_key_col : owner_key_col.to_sym
        key_iv = :"@#{key_sym}"
        key_str = key_sym.name
        key_bit = respond_to?(:_rh_schema_column_bits) ? _rh_schema_column_bits[key_sym] : nil
      end
      eligible = []
      seen_keys = key_iv.nil? ? nil : {}
      shared_keys = nil
      i = 0
      while i < n
        p = peers[i]
        if p.instance_of?(self) && !p.new_record? && !p.destroyed? && !p.instance_variable_get(loaded_iv)
          um = p.instance_variable_get(:@__unloaded_mask)
          uc = p.instance_variable_get(:@__unloaded_columns)
          keep = false
          if um.nil? && uc.nil?
            keep = true
          elsif !owner_key_col.nil?
            if !um.nil?
              keep = key_bit.nil? || (um & key_bit) == 0
            elsif uc.is_a?(::Hash)
              keep = !(uc.key?(key_sym) || uc.key?(key_str))
            elsif uc.is_a?(::Array)
              keep = !(uc.include?(key_sym) || uc.include?(key_str))
            end
          end
          if keep
            eligible << p
            unless seen_keys.nil?
              pk = p.instance_variable_defined?(key_iv) ? p.instance_variable_get(key_iv) : p.public_send(key_sym)
              unless pk.nil?
                if seen_keys.key?(pk)
                  (shared_keys ||= {})[pk] = true
                else
                  seen_keys[pk] = true
                end
              end
            end
          end
        end
        i += 1
      end
      return RH_PEER_MISS if eligible.length < 2
      inflight = Fiber[:__rh_peer_inflight]
      if !inflight.nil? && (ip = inflight[peers]) && ip[assoc]
        return RH_PEER_MISS
      end
      inflight ||= (Fiber[:__rh_peer_inflight] = {}.compare_by_identity)
      ip = (inflight[peers] ||= {})
      ip[assoc] = true
      amap = {}
      begin
        public_send(batch_m, eligible, amap)
      ensure
        ip.delete(assoc)
        inflight.delete(peers) if ip.empty?
      end
      # Revalidate DB generation/snapshot after loading in case a hydration
      # callback wrote or changed snapshots during `batch_m`.
      post_wgen = ::Db.write_generation
      post_snap = ::Db.respond_to?(:read_snapshot_token) ? ::Db.read_snapshot_token : nil
      post_dv = nil
      post_conn = nil
      if post_snap.nil?
        post_dv = ::Db.respond_to?(:current_data_version) ? ::Db.current_data_version : nil
        post_conn = ::Db.respond_to?(:current_dbh) ? ::Db.current_dbh : nil
      end
      context_unchanged = post_wgen == wgen &&
                          (snap_tok ? (post_snap == snap_tok) : (post_snap.nil? && post_dv == dv && post_conn.equal?(dv_conn)))
      has_shared = owner_key_col.nil? || !shared_keys.nil?
      if context_unchanged
        post_cache_valid = Fiber[:__rh_peer_batches_wgen] == wgen &&
                           (snap_tok ? (Fiber[:__rh_peer_batches_snap] == snap_tok) : (Fiber[:__rh_peer_batches_snap].nil? && Fiber[:__rh_peer_batches_dv] == dv && Fiber[:__rh_peer_batches_conn].equal?(dv_conn)))
        if !post_cache_valid || (Fiber[:__rh_peer_batches].nil? && Fiber[:__rh_peer_shared_batches].nil?)
          Fiber[:__rh_peer_batches] = {}.compare_by_identity
          Fiber[:__rh_peer_shared_batches] = nil
          Fiber[:__rh_peer_batches_wgen] = wgen
          Fiber[:__rh_peer_batches_snap] = snap_tok
          Fiber[:__rh_peer_batches_dv] = dv
          Fiber[:__rh_peer_batches_conn] = dv_conn
        end
        if has_shared
          # Keep shared-key batches out of Fiber[:__rh_peer_batches] so direct
          # Hash-lookup callers fall through to Ruby and receive detached copies
          # rather than mutating a single target instance across sibling owners.
          shared_batches = (Fiber[:__rh_peer_shared_batches] ||= {}.compare_by_identity)
          (shared_batches[peers] ||= {})[assoc] = [amap, shared_keys]
        else
          batches = (Fiber[:__rh_peer_batches] ||= {}.compare_by_identity)
          (batches[peers] ||= {})[assoc] = amap
        end
      end
      return RH_PEER_MISS unless amap.key?(key)
      if has_shared && (shared_keys.nil? || shared_keys.key?(key))
        val = amap[key]
        val.nil? ? nil : _rh_detach_peer_value(val)
      else
        amap.delete(key)
      end
    end

    def self.clear_query_caches_for_current_thread
      if defined?(::Db) && ::Db.respond_to?(:query_cache_enabled?) && ::Db.query_cache_enabled?
        if ::Db.respond_to?(:empty_query_cache)
          ::Db.empty_query_cache
        else
          ::Db.query_cache_end
          ::Db.query_cache_begin
        end
      end
      nil
    end
    DIRTY_UNSET = Object.new.freeze unless const_defined?(:DIRTY_UNSET, false)

    def will_save_change_to_attribute?(name, from: DIRTY_UNSET, to: DIRTY_UNSET)
      attribute_changed?(name, from: from, to: to)
    end

    def saved_change_to_attribute?(name, from: DIRTY_UNSET, to: DIRTY_UNSET)
      changes = saved_changes
      key = name.to_s
      return false unless changes.key?(key)
      return true if from.equal?(DIRTY_UNSET) && to.equal?(DIRTY_UNSET)
      pair = changes[key]
      return false unless pair.is_a?(Array)
      return false if !from.equal?(DIRTY_UNSET) && pair[0] != from
      return false if !to.equal?(DIRTY_UNSET) && pair[1] != to
      true
    end

    def self.schema_coded_columns
      EMPTY_SCHEMA_SYMBOLS
    end

    def self.schema_enum_columns
      EMPTY_SCHEMA_SYMBOLS
    end

    def self.schema_uuid_query_columns
      EMPTY_SCHEMA_SYMBOLS
    end

    def self.schema_json_coder_columns
      EMPTY_SCHEMA_SYMBOLS
    end

    def self.schema_column_types
      EMPTY_SCHEMA_HASH
    end

    def self.schema_integer_query_limits
      EMPTY_SCHEMA_HASH
    end

    def self.schema_decimal_scales
      EMPTY_SCHEMA_HASH
    end

    # Rails' `ActiveRecord::ModelSchema::ClassMethods#abstract_class` /
    # `abstract_class?`. Not inherited by subclasses: only the class that
    # declares `primary_abstract_class` (lowered to `def self.abstract?; true; end`)
    # or assigns `self.abstract_class = true` answers `true`.
    def self.abstract_class
      return @abstract_class if instance_variable_defined?(:@abstract_class)
      return abstract? if singleton_class.instance_methods(false).include?(:abstract?)
      nil
    end

    def self.abstract_class=(val)
      @abstract_class = val
    end

    def self.abstract_class?
      if instance_variable_defined?(:@abstract_class)
        @abstract_class == true
      else
        singleton_class.instance_methods(false).include?(:abstract?) && abstract? == true
      end
    end

    # Rails' `ActiveRecord::Encryption::EncryptableRecord.encrypted_attributes`
    # defaults to `nil` on models without `encrypts` declarations.
    def self.encrypted_attributes
      return @encrypted_attributes if instance_variable_defined?(:@encrypted_attributes)
      return superclass.encrypted_attributes if superclass.respond_to?(:encrypted_attributes)
      nil
    end

    def self.encrypted_attributes=(attrs)
      @encrypted_attributes = attrs
    end

    def self._rh_assoc_proxy_slots(name)
      epoch = ActiveRecord::Base._rh_assoc_slots_epoch
      if @_rh_assoc_slots_epoch != epoch
        @_rh_assoc_slots_epoch = epoch
        @_rh_assoc_slots = {}
      end
      cache = (@_rh_assoc_slots ||= {})
      slots = cache[name]
      return slots unless slots.nil?
      sname = name.to_s
      # Not respond_to?: an app's `respond_to_missing?` that takes every predicate made each association rich text.
      slots = if sname.start_with?("rich_text_") && method_defined?(:"#{sname}_loaded?")
        attr = sname.delete_prefix("rich_text_")
        [:"@__rich_text_#{attr}_loaded", :"@__rich_text_#{attr}", -sname, nil].freeze
      elsif method_defined?(:"rich_text_#{sname}_loaded?")
        [:"@__rich_text_#{sname}_loaded", :"@__rich_text_#{sname}", -"rich_text_#{sname}", nil].freeze
      else
        lazy_cache_reader = :"__#{sname}_cache"
        has_lazy_cache = method_defined?(lazy_cache_reader) || private_method_defined?(lazy_cache_reader)
        [:"@#{sname}_loaded", :"@#{sname}_cache", -sname, has_lazy_cache ? lazy_cache_reader : nil].freeze
      end
      key = name.is_a?(Symbol) ? name : -sname
      cache[key] = slots
    end

    def self._rh_schema_column_set
      @_rh_schema_column_set ||= begin
        set = {}
        schema_columns.each { |c| set[c] = true }
        set.freeze
      end
    end

    def self._rh_schema_column_bits
      @_rh_schema_column_bits ||= begin
        cols = schema_columns
        if cols.length <= 60
          bits = {}
          cols.each_with_index { |c, idx| bits[c] = (1 << idx) }
          bits.freeze
        else
          EMPTY_SCHEMA_HASH
        end
      end
    end

    def self._rh_schema_attr_api_set
      @_rh_schema_attr_api_set ||= begin
        names = schema_attribute_api_names
        if names.empty?
          EMPTY_SCHEMA_HASH
        else
          set = {}
          names.each { |c| set[c] = true }
          set.freeze
        end
      end
    end

    alias_method :_shared_assign_attributes_hash, :_assign_attributes_hash if method_defined?(:_assign_attributes_hash) && !method_defined?(:_shared_assign_attributes_hash)

    def _assign_attributes_hash(attributes)
      if !attributes.is_a?(Hash) && !attributes.is_a?(Array)
        if attributes.instance_variable_defined?(:@__rh_permitted_values)
          attributes = attributes.to_h
        elsif attributes.respond_to?(:permitted?)
          raise ActiveModel::ForbiddenAttributesError unless attributes.permitted?
          attributes = attributes.to_h
        elsif attributes.respond_to?(:to_hash)
          attributes = attributes.to_hash
        end
      end
      _shared_assign_attributes_hash(attributes)
    end

    class << self
      alias_method :_shared_find_by, :find_by
    end

    def self.find_by(conditions = nil, *args, **kwargs)
      if conditions.is_a?(String) || conditions.is_a?(Array)
        return where(conditions, *args).limit(1).first
      end
      if conditions.nil? && !kwargs.empty?
        return where(kwargs).limit(1).first
      end
      if conditions.is_a?(Hash)
        conds = kwargs.empty? ? conditions : conditions.merge(kwargs)
        return where(conds).limit(1).first
      end
      _shared_find_by(conditions)
    end

    def self.find_by!(conditions = nil, *args, **kwargs)
      result = find_by(conditions, *args, **kwargs)
      raise RecordNotFound.new("Couldn't find #{name}", name, primary_key) if result.nil?
      result
    end

    def self.first_or_initialize(attrs = nil, &block)
      all.first_or_initialize(attrs, &block)
    end

    def self.first_or_create(attributes = nil, &block)
      _all_in_scope.first_or_create(attributes, &block)
    end

    def self.first_or_create!(attributes = nil, &block)
      _all_in_scope.first_or_create!(attributes, &block)
    end

    # Rails' `all` clones the current scope, which keeps the association it was built off: the record joins that list,
    # and an unsaved owner refuses it. The shared `all` copies only the query.
    def self._all_in_scope
      scope = ActiveRecord::Relation.current_scope_for(self)
      scope.nil? ? all : scope.unloaded_spawn
    end

    def self.cache
      was = Db.query_cache_enabled?
      Db.query_cache_begin unless was
      begin
        yield
      ensure
        Db.query_cache_end unless was
      end
    end

    # Rails' `sanitize_sql([sql, *binds])` supporting both positional `?` and
    # named `:key` Hash binds across full UTF-8, skipping single- and double-
    # quoted SQL literals (including doubled `''`/`""` escapes) and `::` casts.
    class << self
      alias_method :_shared_sanitize_sql, :sanitize_sql
    end

    def self._escape_sql_bind(value)
      value = value.to_a if value.is_a?(Set)
      if value.is_a?(Array)
        value.empty? ? "NULL" : value.map { |v| _escape_sql_bind(v) }.join(", ")
      elsif value.is_a?(ActiveRecord::Relation)
        value.to_sql
      elsif value.is_a?(ActiveRecord::Base)
        ActiveRecord.adapter.escape_value(value._primary_key_value)
      else
        ActiveRecord.adapter.escape_value(value)
      end
    end

    def self.sanitize_sql(statement)
      return _shared_sanitize_sql(statement) unless statement.is_a?(Array)
      return "" if statement.empty?
      sql = statement[0].to_s
      if statement.length == 2 && statement[1].is_a?(Hash)
        return _sanitize_sql_named(sql, statement[1])
      end
      unless sql.ascii_only?
        has_special = false
        idx = 1
        while idx < statement.length
          v = statement[idx]
          if v.is_a?(Array) || v.is_a?(Set) || v.is_a?(ActiveRecord::Base) || v.is_a?(ActiveRecord::Relation)
            has_special = true
            break
          end
          idx += 1
        end
        return _shared_sanitize_sql(statement) unless has_special
        return _sanitize_sql_positional_unicode(sql, statement)
      end
      out = +""
      bind = 1
      copied = 0
      n = sql.bytesize
      q = sql.index("?")
      s = sql.index("'")
      d = sql.index("\"")
      while q
        open = s && s < q ? s : nil
        open = d if d && d < q && (open.nil? || d < open)
        if open
          close = sql.index(open == s ? "'" : "\"", open + 1)
          break if close.nil?
          from = close + 1
          s = sql.index("'", from) if s && s < from
          d = sql.index("\"", from) if d && d < from
          q = sql.index("?", from) if q < from
          next
        end
        out << sql.byteslice(copied, q - copied) if q > copied
        if bind < statement.length
          out << _escape_sql_bind(statement[bind])
          bind += 1
        end
        copied = q + 1
        q = sql.index("?", copied)
      end
      out << sql.byteslice(copied, n - copied) if copied < n
      out.empty? ? "" : out
    end
    class << self
      alias_method :sanitize_sql_array, :sanitize_sql
    end

    POSITIONAL_SQL_TOKEN_RE = /'(?:''|[^'])*(?:'|\z)|"(?:""|[^"])*(?:"|\z)|\?/.freeze
    NAMED_SQL_TOKEN_RE = /'(?:''|[^'])*(?:'|\z)|"(?:""|[^"])*(?:"|\z)|--[^\n]*|\/\*[\s\S]*?(?:\*\/|\z)|::+|:[A-Za-z_][A-Za-z0-9_]*/.freeze

    def self._sanitize_sql_positional_unicode(sql, statement)
      return sql.empty? ? "" : sql.dup unless sql.include?("?")
      bind = 1
      len = statement.length
      sql.gsub(POSITIONAL_SQL_TOKEN_RE) do |tok|
        if tok == "?"
          if bind < len
            val = _escape_sql_bind(statement[bind])
            bind += 1
            val
          else
            ""
          end
        else
          tok
        end
      end
    end

    def self._sanitize_sql_named(sql, values)
      return sql.empty? ? "" : sql.dup unless sql.include?(":")
      sql.gsub(NAMED_SQL_TOKEN_RE) do |tok|
        if tok.getbyte(0) == 58 && tok.getbyte(1) != 58
          key_str = tok.byteslice(1, tok.bytesize - 1)
          key_sym = key_str.to_sym
          if values.key?(key_sym)
            _escape_sql_bind(values[key_sym])
          elsif values.key?(key_str)
            _escape_sql_bind(values[key_str])
          else
            raise ActiveRecord::StatementInvalid, "missing value for :#{key_str} in #{sql}"
          end
        else
          tok
        end
      end
    end

    # Rails record equality: same class + same persisted id (AR core's
    # `==`). Without it, `@showing_user != @user` compares OBJECT
    # IDENTITY — two hydrations of the same row are never equal, so
    # users/show rendered its own-profile "Send a Message" subnav for
    # everyone. `eql?`/`hash` follow AR core so Hash/Set membership
    # agrees with `==`.
    #
    # AR core guards on `!id.nil?`, but an unsaved record's `id` is 0 here
    # (roundhouse#1478), so that guard let any two new records of a class
    # be equal and hash alike: `[a, b].uniq` kept one. A record has a key
    # when it was saved (`persisted?`, or `destroyed?`: a destroyed record
    # keeps its id) or was given an id that isn't the unsaved one: 0, or
    # `""` for a string primary key such as a uuid. Both sides need one,
    # so `==` stays symmetric, as Rails' is for a new record built with an
    # id (`Article.new(id: 1) == Article.find(1)`).
    def ==(other)
      return true if equal?(other)
      return false unless other.instance_of?(self.class)
      my_id = id
      other_id = other.id
      return false unless my_id == other_id
      return true if my_id.instance_of?(::Integer) && my_id != 0
      _key_given?(my_id) || (_equality_key? && other._equality_key?)
    end
    alias eql? ==

    def hash
      my_id = id
      if (my_id.instance_of?(::Integer) && my_id != 0) || _key_given?(my_id) || persisted? || destroyed?
        self.class.hash ^ my_id.hash
      else
        super
      end
    end

    # AR core's `<=>`: records of one class order by their keys
    # (`to_key`, nil for a record without one), so `[bob, dave].sort`
    # sorts by id; another class compares as Object's does.
    def <=>(other)
      return super unless other.is_a?(self.class)
      mine = _equality_key? ? [id] : nil
      theirs = other._equality_key? ? [other.id] : nil
      mine <=> theirs
    end

    def _equality_key?
      persisted? || destroyed? || _key_given?(id)
    end

    # A key of several columns is a list, and one with a nil part names no record.
    def _key_given?(key)
      return false if key.nil? || key == 0 || key == ""
      !key.is_a?(Array) || !key.include?(nil)
    end
  
    # Rails' `errors[attribute]` asked with a name the lowering does not see (`object.errors[attribute_name]` in a
    # gem's builder): the accumulator answers it from the details, an Integer index as the Array it is. So does
    # `messages`, read from code the compiler does not lower (a spec's `errors.messages.dig(:title)`), and
    # `Enumerable` iteration (`each`, `map`, `select`, `first`, etc.), which in Rails 8 yields `ActiveModel::Error`
    # objects (`attribute` Symbol, `type`, `message`, `full_message`) while `to_a`/`full_messages` stay Strings.
    class ErrorMessages < Array
      class ErrorEntry
        def initialize(detail)
          @detail = detail
        end

        def attribute
          @detail.attribute.to_sym
        end

        def type
          @detail.symbolic ? @detail.kind.to_sym : @detail.kind
        end
        alias raw_type type

        def message
          @detail.message
        end

        def full_message
          @detail.full_message
        end

        def options
          {}
        end

        def details
          { error: type }
        end

        def to_s
          @detail.full_message
        end

        def include?(other)
          @detail.full_message.include?(other)
        end

        def match?(pattern, type_or_pos = nil)
          if pattern.is_a?(Symbol)
            return false unless attribute == pattern
            return true if type_or_pos.nil?
            return type == type_or_pos || message == type_or_pos
          end
          type_or_pos.nil? ? @detail.full_message.match?(pattern) : @detail.full_message.match?(pattern, type_or_pos)
        end

        def =~(pattern)
          @detail.full_message =~ pattern
        end

        def start_with?(*prefixes)
          @detail.full_message.start_with?(*prefixes)
        end

        def end_with?(*suffixes)
          @detail.full_message.end_with?(*suffixes)
        end

        def ==(other)
          return @detail.full_message == other if other.is_a?(String)
          return attribute == other.attribute && type == other.type && message == other.message if other.is_a?(ErrorEntry)
          super
        end
      end

      def initialize(record, messages)
        super(messages)
        @record = record
      end

      def [](*args)
        key = args.first
        args.size == 1 && (key.is_a?(Symbol) || key.is_a?(String)) ? @record.error_messages_for(key.to_s) : super
      end

      def clear
        @record.error_details.clear
        super
        self
      end

      def messages
        ActiveSupport.errors_messages(@record.error_details)
      end

      def full_messages
        to_a
      end

      def to_a
        Array.new(self)
      end

      def each(&block)
        return enum_for(:each) unless block_given?
        _error_entries.each(&block)
        self
      end

      def map(&block)
        return enum_for(:map) unless block_given?
        _error_entries.map(&block)
      end
      alias collect map

      def flat_map(&block)
        return enum_for(:flat_map) unless block_given?
        _error_entries.flat_map(&block)
      end

      def select(&block)
        return enum_for(:select) unless block_given?
        _error_entries.select(&block)
      end
      alias filter select

      def reject(&block)
        return enum_for(:reject) unless block_given?
        _error_entries.reject(&block)
      end

      def filter_map(&block)
        entries = _error_entries
        return entries.filter_map unless block_given?
        entries.filter_map(&block)
      end

      def find(*args, &block)
        entries = _error_entries
        return entries.find(*args) unless block_given?
        entries.find(*args, &block)
      end
      alias detect find

      def first(*args)
        _error_entries.first(*args)
      end

      def group_by(&block)
        entries = _error_entries
        return entries.group_by unless block_given?
        entries.group_by(&block)
      end

      def each_with_object(memo, &block)
        entries = _error_entries
        return entries.each_with_object(memo) unless block_given?
        entries.each_with_object(memo, &block)
      end

      def sort_by(&block)
        entries = _error_entries
        return entries.sort_by unless block_given?
        entries.sort_by(&block)
      end

      def count(*args, &block)
        block_given? ? _error_entries.count(&block) : super
      end

      def any?(*args, &block)
        block_given? ? _error_entries.any?(&block) : super
      end

      def none?(*args, &block)
        block_given? ? _error_entries.none?(&block) : super
      end

      def all?(*args, &block)
        block_given? ? _error_entries.all?(&block) : super
      end

      def attribute_names
        @record.error_details.map { |d| d.attribute.to_sym }.uniq
      end
      def objects
        @record.error_details
      end

      def where(attribute, type = nil, **_options)
        attr = attribute.to_s
        if type.nil?
          @record.error_details.select { |e| e.attribute == attr }
        elsif type.is_a?(Symbol)
          kind = type.to_s
          @record.error_details.select { |e| e.attribute == attr && e.symbolic && e.kind == kind }
        else
          kind = type.to_s
          @record.error_details.select { |e| e.attribute == attr && !e.symbolic && e.kind == kind }
        end
      end

      def of_kind?(attribute, type = :invalid)
        if type.is_a?(Symbol)
          where(attribute, type).any?
        else
          @record.error_messages_for(attribute.to_s).include?(type.to_s)
        end
      end

      def added?(attribute, type = :invalid, **options)
        if type.is_a?(Symbol)
          matches = where(attribute, type, **options)
          if options.empty?
            matches.any? { |e| !e.respond_to?(:optionless) || e.optionless }
          else
            matches.any?
          end
        else
          @record.error_messages_for(attribute.to_s).include?(type.to_s)
        end
      end

      def delete(attribute, type = nil)
        attr = attribute.to_s
        removed = []
        @record.error_details.reject! do |e|
          match = e.attribute == attr && (type.nil? || (e.symbolic == type.is_a?(Symbol) && e.kind == type.to_s))
          removed << e.message if match
          match
        end
        if !removed.empty?
          replace(@record.error_details.map(&:full_message))
          removed
        else
          nil
        end
      end

      def full_messages_for(attribute)
        @record.error_full_messages_for(attribute.to_s)
      end

      def messages_for(attribute)
        @record.error_messages_for(attribute.to_s)
      end

      def include?(attribute)
        if attribute.is_a?(Symbol) || attribute.is_a?(String)
          where(attribute).any? || super
        else
          super
        end
      end
      alias_method :key?, :include?
      alias_method :has_key?, :key?

      def to_hash(full_messages = false)
        out = {}
        @record.error_details.each do |e|
          (out[e.attribute.to_sym] ||= []) << (full_messages ? e.full_message : e.message)
        end
        out
      end

      def details
        out = {}
        @record.error_details.each do |e|
          (out[e.attribute.to_sym] ||= []) << { error: _detail_type(e) }
        end
        out
      end

      def merge!(other)
        return self if equal?(other)
        if other.respond_to?(:objects)
          other.objects.dup.each do |e|
            optless = e.respond_to?(:optionless) ? e.optionless : true
            _append_error_detail(e.attribute, _detail_type(e), e.message, optless)
          end
        elsif other.respond_to?(:each)
          other.each { |m| add(:base, m.to_s) }
        end
        self
      end

      def import(error, override_options = {})
        attr = (override_options[:attribute] || error.attribute).to_s
        type = override_options.key?(:type) ? override_options[:type] : _detail_type(error)
        optless = error.respond_to?(:optionless) ? error.optionless : true
        _append_error_detail(attr, type, error.message, optless)
      end

      # Runtime fallback for `errors.add(attribute, type = :invalid, **options)`
      # when a dynamic attribute or unlowered keyword form (`errors.add(:url, :invalid, message: "...")`)
      # reaches CRuby without compile-time `lower::errors_add` expansion.
      DEFAULT_ERROR_MESSAGES = {
        invalid: "is invalid",
        blank: "can't be blank",
        empty: "can't be empty",
        taken: "has already been taken",
        present: "must be blank",
        accepted: "must be accepted",
        inclusion: "is not included in the list",
        exclusion: "is reserved",
        confirmation: "doesn't match"
      }.freeze

      def add(attribute, type = :invalid, **options)
        attr = attribute.to_s
        symbolic = type.is_a?(Symbol)
        kind = type.to_s
        msg = if !options[:message].nil?
          raw = options[:message]
          raw = raw.call if raw.respond_to?(:call)
          raw.is_a?(Symbol) ? _resolve_error_symbol(raw, options, attr) : raw.to_s
        elsif symbolic
          _resolve_error_symbol(type, options, attr)
        elsif type.respond_to?(:call)
          type.call.to_s
        else
          kind
        end
        optionless = options.all? { |k, _| k == :message || k == :strict }
        _append_error_detail(attr, type, msg, optionless)
      end

      def generate_message(attribute, type = :invalid, options = {})
        opts = options.is_a?(Hash) ? options : {}
        if opts.key?(:message) && !opts[:message].nil?
          raw = opts[:message]
          if raw.is_a?(Symbol)
            type = raw
          elsif raw.respond_to?(:call)
            return raw.arity == 2 ? raw.call(@record, opts).to_s : raw.call.to_s
          else
            return raw.to_s
          end
        end
        if type.respond_to?(:call)
          return type.arity == 2 ? type.call(@record, opts).to_s : type.call.to_s
        end
        return type.to_s unless type.is_a?(Symbol)
        _resolve_error_symbol(type, opts, attribute.to_s)
      end

      private

      def _append_error_detail(attribute, type, msg, optionless)
        attr = attribute.to_s
        symbolic = type.is_a?(Symbol)
        kind = type.to_s
        full = if attr == "base"
          msg
        else
          human = @record.class.respond_to?(:human_attribute_name) ? @record.class.human_attribute_name(attr) : ActiveSupport.humanize(attr.tr(".", "_"))
          format = _errors_format
          format.nil? ? "#{human} #{msg}" : format.gsub("%{attribute}") { human }.gsub("%{message}") { msg.to_s }
        end
        self << full
        detail = ActiveRecord::ErrorDetail.new(attr, kind, msg, full, symbolic, optionless)
        @record.error_details << detail
        detail
      end

      # `errors.format` of the app's locale, where it has one: ja writes no space between the two.
      def _errors_format
        return nil unless defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup) && ::I18n.respond_to?(:locale)
        locale = ::I18n.respond_to?(:locale_name) ? ::I18n.locale_name(::I18n.locale) : ::I18n.locale.to_s
        ::I18n.runtime_lookup(locale, "errors.format", nil)
      end

      def _detail_type(detail)
        if detail.respond_to?(:type)
          detail.type
        elsif detail.respond_to?(:symbolic) && detail.symbolic
          detail.kind.to_sym
        else
          detail.kind
        end
      end

      def _error_entries
        details = @record.error_details
        entries = details.map { |d| ErrorEntry.new(d) }
        if length > details.length
          seen = Hash.new(0)
          details.each { |d| seen[d.full_message.to_s] += 1 }
          to_a.each do |msg|
            key = msg.to_s
            if seen[key] > 0
              seen[key] -= 1
            else
              entries << ErrorEntry.new(ActiveRecord::ErrorDetail.new("base", key, key, key, false, true))
            end
          end
        end
        entries
      end

      def _error_i18n_model_keys
        klass = @record.class
        keys = []
        while klass && klass != ActiveRecord::Base && klass != Object && klass != BasicObject
          if klass.respond_to?(:model_name) && klass.model_name.respond_to?(:i18n_key)
            keys << klass.model_name.i18n_key.to_s
          elsif klass.name
            keys << klass.name.to_s.gsub("::", "/").gsub(/([A-Z\d]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase
          end
          break unless klass.respond_to?(:superclass)
          klass = klass.superclass
        end
        keys.uniq
      end

      def _error_i18n_candidate_keys(sym, attribute)
        scope = @record.class.respond_to?(:i18n_scope) ? @record.class.i18n_scope.to_s : "activerecord"
        attr = attribute.nil? ? nil : attribute.to_s
        keys = []
        _error_i18n_model_keys.each do |mk|
          keys << "#{scope}.errors.models.#{mk}.attributes.#{attr}.#{sym}" unless attr.nil? || attr.empty?
          keys << "#{scope}.errors.models.#{mk}.#{sym}"
        end
        keys << "#{scope}.errors.messages.#{sym}"
        keys << "errors.attributes.#{attr}.#{sym}" unless attr.nil? || attr.empty?
        keys << "errors.messages.#{sym}"
        keys
      end

      def _resolve_error_symbol(sym, options, attribute = nil)
        opts = options.is_a?(Hash) ? options.reject { |k, _| k == :message || k == :strict } : {}
        keys = _error_i18n_candidate_keys(sym, attribute)
        if !(defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup)) && File.exist?(File.expand_path("i18n_locale.rb", __dir__))
          require_relative "i18n_locale"
        end
        if defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup) && ::I18n.respond_to?(:locale)
          loc = ::I18n.respond_to?(:locale_name) ? ::I18n.locale_name(::I18n.locale) : ::I18n.locale.to_s
          count = opts[:count]
          keys.each do |key|
            text = ::I18n.runtime_lookup(loc, key, count)
            next if text.nil?
            return ::I18n.respond_to?(:interpolate_runtime) ? ::I18n.interpolate_runtime(text, opts, false).to_s : text.to_s
          end
        elsif defined?(::I18n) && ::I18n.respond_to?(:t)
          keys.each do |key|
            translated = begin
              ::I18n.t(key.to_sym, **opts, default: :"__rh_missing__")
            rescue StandardError
              :"__rh_missing__"
            end
            return translated.to_s unless translated == :"__rh_missing__"
          end
        end
        DEFAULT_ERROR_MESSAGES.fetch(sym) { sym.to_s.tr("_", " ") }
      end
    end

    # Rails' `ActiveRecord::AutosaveAssociation#destroyed_by_association`:
    # nil on direct destroys, or the parent association reflection during
    # dependent destruction. Avoids NameError in `before_destroy`/`after_destroy`
    # callbacks that guard on `unless destroyed_by_association`.
    attr_accessor :destroyed_by_association

    # Base's constructor without the two error lists: a record makes them when one is first read,
    # as Rails' `errors` does (`@errors ||= Errors.new(self)`). A page builds many records it never
    # validates, Campfire's room page about 130, and each made two empty Arrays. The shared body
    # (base.rb) keeps them for the strict targets, whose `@errors` holds no nil; it stays reachable
    # as `_shared_initialize`, so a test can hold the two to the same ivars.
    alias_method :_shared_initialize, :initialize

    def initialize(_attrs = {})
      @id_previously_changed = false
      @persisted = false
      @destroyed = false
    end

    # Accept arbitrary forwarded arguments (`def create_or_update(...); super; end`)
    # from concerns and subclasses overriding Rails' `ActiveRecord::Persistence#create_or_update`.
    def create_or_update(*, **, &)
      _perform_create_or_update
    end

    # Current-locale I18n attribute name lookup for CRuby/JRuby (honoring
    # dynamic `I18n.locale` changes and ancestor model keys while letting
    # subclasses override `self.human_attribute_name` directly).
    def self.human_attribute_name(attr, options = {})
      attr_str = attr.to_s
      if defined?(::I18n) && ::I18n.respond_to?(:runtime_lookup) && ::I18n.respond_to?(:locale)
        given = options.is_a?(Hash) ? options[:locale] : nil
        loc = ::I18n.respond_to?(:locale_name) ? ::I18n.locale_name(given) : (given || ::I18n.locale).to_s
        scope = respond_to?(:i18n_scope) ? i18n_scope.to_s : "activerecord"
        klass = self
        while klass && klass != ActiveRecord::Base && klass != Object && klass != BasicObject
          mk = if klass.respond_to?(:model_name) && klass.model_name.respond_to?(:i18n_key)
            klass.model_name.i18n_key.to_s
          elsif klass.name
            klass.name.to_s.gsub("::", "/").gsub(/([A-Z\d]+)([A-Z][a-z])/, '\1_\2').gsub(/([a-z\d])([A-Z])/, '\1_\2').downcase
          end
          if mk
            found = ::I18n.runtime_lookup(loc, "#{scope}.attributes.#{mk}.#{attr_str}", nil)
            return found.to_s unless found.nil?
          end
          break unless klass.respond_to?(:superclass)
          klass = klass.superclass
        end
        found = ::I18n.runtime_lookup(loc, "attributes.#{attr_str}", nil)
        return found.to_s unless found.nil?
      end
      if options.is_a?(Hash) && options[:default]
        return options[:default].to_s
      end
      ActiveSupport.humanize(attr_str.tr(".", "_"))
    end

    def _restrict_dependent_destroy_error(assoc_name, kind, human_record)
      record_label = if self.class.respond_to?(:human_attribute_name)
        self.class.human_attribute_name(assoc_name).downcase
      else
        human_record
      end
      errors.add(:base, :"restrict_dependent_destroy.#{kind}", record: record_label)
      nil
    end

    NO_ATTRIBUTE_API_NAMES = [].freeze

    # The shared body (base.rb) builds this empty list at each ask, and a chain on an association asks
    # `has_attribute?` of each row it loads. A model with `attribute` names answers its own, frozen by
    # `emit::ruby::record_reads`.
    def self.schema_attribute_api_names
      NO_ATTRIBUTE_API_NAMES
    end

    def self.schema_attribute_api_casting_names
      NO_ATTRIBUTE_API_NAMES
    end

    NO_ERROR_MESSAGES = [].freeze

    def errors
      e = @errors
      return @errors = ErrorMessages.new(self, NO_ERROR_MESSAGES) if e.nil?
      @errors = ErrorMessages.new(self, e) if e.instance_of?(Array)
      @errors
    end

    def error_details
      @error_details ||= []
    end

    # The Dirty baseline a hydrated row takes through `_note_hydrated`, copied as a table: the shared body
    # (connection.rb) builds the copy key by key, hashing and storing each column of each row again, and a
    # page hydrates many rows (Campfire's room page about 130). That copy is always a plain Hash;
    # `transform_values` keeps an identity Hash's comparison and the indifferent Hash answers its own class,
    # so those two are copied the old way. The shared body stays reachable as `_shared_attributes_snapshot`.
    alias_method :_shared_attributes_snapshot, :_attributes_snapshot

    def _attributes_snapshot
      snap = attributes.transform_values { |value| value.is_a?(Array) ? value.dup : value }
      snap.instance_of?(Hash) && !snap.compare_by_identity? ? snap : {}.merge!(snap)
    end

    # Whether `attributes` is, for a row of this class, the method the compiler wrote for its model, which the model
    # marks with an alias (src/emit/ruby/record_reads.rs). A subclass, a module or a macro of the app may write
    # another. Ruby is asked once per class, at its first row.
    def self._attributes_as_written?
      return @__attributes_as_written unless @__attributes_as_written.nil?
      @__attributes_as_written = instance_method(:attributes) == instance_method(:_attributes_as_written)
    end

    # The same of the rest of the baseline: the copy and the typed_store texts are the ones written here.
    def self._baseline_as_written?
      return @__baseline_as_written unless @__baseline_as_written.nil?
      here = %i[_attributes_snapshot _typed_store_stored].all? { |name| instance_method(name).owner.equal?(ActiveRecord::Base) }
      @__baseline_as_written = here && _attributes_as_written?
    end

    # `_note_hydrated` for a model whose `attributes`, as the compiler wrote it, builds a new Hash of plain values at
    # each call: that Hash is the baseline, without a copy.
    def _note_hydrated_as_built
      return _note_hydrated unless self.class._baseline_as_written?
      @__last_saved_attributes = attributes
      @__rh_raw_row = nil
      @__rh_raw_cols = nil
      @__touched_updated_at = nil
      @__unloaded_writes = nil
      nil
    end

    def self._rh_cow_lazy_dirty?
      false
    end

    def _clear_lazy_dirty
      @__rh_raw_row = nil
      @__rh_raw_cols = nil
      nil
    end

    def _has_dirty_baseline?
      !@__last_saved_attributes.nil? || !@__rh_raw_row.nil?
    end

    # Lazy Dirty baseline for records hydrated directly from a DB row: zero
    # Hash/RawBaseline allocation on read-only rows, materialized identically
    # via `_attributes_snapshot` on first Dirty/save/rollback/mutation access.
    # Copy-on-first-write models set `@__rh_raw_row = true` without retaining
    # the SQLite row Array and snapshot `self` before the first attribute write.
    def _dirty_baseline
      base = @__last_saved_attributes
      return base unless base.nil?
      raw = @__rh_raw_row
      return nil if raw.nil?
      cols = @__rh_raw_cols
      @__rh_raw_row = nil
      @__rh_raw_cols = nil
      @__last_saved_attributes = if raw.equal?(true)
        respond_to?(:_rh_cow_dirty_baseline) ? _rh_cow_dirty_baseline : _attributes_snapshot
      elsif cols
        self.class._rh_snapshot_from_selected_row(cols, raw)
      else
        self.class._rh_snapshot_from_row(raw)
      end
    end

    def id_previously_changed?
      @id_previously_changed == true
    end

    def saved_change_to_id?
      @id_previously_changed == true
    end

    def previously_new_record?
      @id_previously_changed == true
    end

    def _restore_attribute_and_unloaded(name)
      wrote = @__unloaded_writes
      was_unloaded = !wrote.nil? && wrote.include?(name)
      restore_attribute!(name)
      if was_unloaded
        live = @__unloaded_writes
        unless live.nil?
          live.delete(name)
          @__unloaded_writes = nil if live.empty?
        end
        column = name.to_sym
        unloaded = @__unloaded_columns
        if unloaded.nil?
          @__unloaded_columns = { column => true }
        elsif unloaded.is_a?(Hash)
          if unloaded.frozen?
            unloaded = unloaded.dup
            @__unloaded_columns = unloaded
          end
          unloaded[column] = true
        else
          if unloaded.frozen?
            unloaded = unloaded.dup
            @__unloaded_columns = unloaded
          end
          unloaded.push(column) unless unloaded.include?(column)
        end
        if (bit = self.class._rh_schema_column_bits[column])
          @__unloaded_mask = (@__unloaded_mask || 0) | bit
        end
      end
      nil
    end

    # Copy-on-write `_note_loaded` so partial-SELECT rows can share one frozen
    # `@__unloaded_columns` Hash (O(1) `#include?`) or Array without per-row allocations.
    def _note_loaded(name)
      unloaded = @__unloaded_columns
      return nil if unloaded.nil?
      return nil unless unloaded.include?(name)
      if unloaded.frozen?
        unloaded = unloaded.dup
        @__unloaded_columns = unloaded
      end
      unloaded.delete(name)
      if unloaded.empty?
        @__unloaded_columns = nil
        @__unloaded_mask = nil
      elsif (bit = self.class._rh_schema_column_bits[name]) && @__unloaded_mask
        m = @__unloaded_mask & ~bit
        @__unloaded_mask = m == 0 ? nil : m
      end
      wrote = @__unloaded_writes
      key = name.to_s
      if wrote.nil?
        @__unloaded_writes = [key]
      else
        wrote.push(key) unless wrote.include?(key)
      end
      nil
    end

    def self._rh_snapshot_from_row(raw)
      allocate._hydrate_from_row_cols(raw)._attributes_snapshot
    end

    def self._rh_selected_plan(cols, types)
      cache = (@__rh_selected_plans ||= {})
      key = types ? [cols, types] : cols
      hit = cache[key]
      return hit unless hit.nil?
      specs = _rh_hydrate_specs
      pk = primary_key.to_s
      api_writers = nil
      if respond_to?(:schema_attribute_api_casting_names)
        api_names = schema_attribute_api_casting_names
        if api_names && !api_names.empty?
          api_writers = {}
          api_names.each do |a|
            w = :"#{a}="
            api_writers[a.to_s] = w if method_defined?(w)
          end
        end
      end
      # Last column wins for duplicate names, matching `SqliteAdapter.each_row`.
      last_col_idx = {}
      i = 0
      n = cols.length
      while i < n
        last_col_idx[cols[i]] = i
        i += 1
      end
      col_ops = []
      alias_ops = []
      declared_ops = []
      present = {}
      last_col_idx.each do |col_name, idx|
        if (spec = specs[col_name])
          present[col_name] = true
          col_ops << [idx, spec[0], spec[1]].freeze
        else
          col_type = types ? types[idx] : nil
          if api_writers && (writer = api_writers[col_name])
            declared_ops << [idx, writer, col_type].freeze
          end
          alias_ops << [idx, -col_name, col_type].freeze
        end
      end
      missing = nil
      unloaded_mask = 0
      col_bits = _rh_schema_column_bits
      schema_columns.each do |c|
        s = c.to_s
        next if present.key?(s) || s == pk
        (missing ||= {})[c] = true
        if (bit = col_bits[c])
          unloaded_mask |= bit
        end
      end
      unloaded = missing.nil? ? nil : missing.freeze
      unloaded_mask = nil if unloaded_mask == 0
      missing_pk_ivar = nil
      if !pk.empty? && !present.key?(pk)
        pk_spec = specs[pk]
        missing_pk_ivar = pk_spec ? pk_spec[1] : (:"@#{pk}" if schema_columns.include?(pk.to_sym))
      end
      alias_names = alias_ops.empty? ? nil : alias_ops.map { |a| a[1] }.freeze
      alias_types = alias_ops.empty? ? nil : alias_ops.map { |a| a[2] }.freeze
      declared_types = declared_ops.empty? ? nil : declared_ops.map { |d| d[2] }.freeze
      compiled_batch = _rh_compile_selected_hydrator(col_ops, alias_ops, unloaded, unloaded_mask, declared_ops, missing_pk_ivar)
      plan = [
        col_ops.freeze,
        alias_ops.empty? ? nil : alias_ops.freeze,
        unloaded,
        declared_ops.empty? ? nil : declared_ops.freeze,
        missing_pk_ivar,
        compiled_batch,
        alias_names,
        alias_types,
        declared_types,
        unloaded_mask
      ].freeze
      cache.clear if cache.size >= 64
      cache[key] = plan
    end

    RH_MAX_COMPILED_SELECTED_PLANS = 32
    RH_VALID_IVAR_RE = /\A@[A-Za-z_][A-Za-z0-9_]*\z/.freeze
    RH_VALID_SETTER_RE = /\A[A-Za-z_][A-Za-z0-9_]*=\z/.freeze
    RH_SEL_COMPILE_MUTEX = Mutex.new

    def self._rh_slot_scale(ivar)
      schema_decimal_scales[ivar.name.delete_prefix("@").to_sym]
    end

    def self._rh_compile_selected_hydrator(col_ops, alias_ops, unloaded, unloaded_mask, declared_ops, missing_pk_ivar)
      RH_SEL_COMPILE_MUTEX.synchronize do
        count = @_rh_sel_compiled_count || 0
        return nil if count >= RH_MAX_COMPILED_SELECTED_PLANS
        return nil if missing_pk_ivar && !RH_VALID_IVAR_RE.match?(missing_pk_ivar.name)
        col_ops.each do |op|
          if op[1] == :array_raw
            return nil unless RH_VALID_SETTER_RE.match?(op[2].name)
          else
            return nil unless RH_VALID_IVAR_RE.match?(op[2].name)
          end
        end
        declared_ops.each do |dop|
          return nil unless RH_VALID_SETTER_RE.match?(dop[1].name)
        end

        id = count
        @_rh_sel_compiled_count = count + 1
        inst_name = :"__rh_sel_hyd_#{id}"
        batch_name = :"__rh_sel_batch_#{id}"
        lazy_dirty = respond_to?(:_rh_lazy_dirty_eligible?) && _rh_lazy_dirty_eligible?
        cow_dirty = lazy_dirty && respond_to?(:_rh_cow_lazy_dirty?) && _rh_cow_lazy_dirty?
        after_init = respond_to?(:_rh_hydrate_after_initialize?) && _rh_hydrate_after_initialize?

        lines = +"def #{inst_name}(raw, cols, unloaded, alias_names, alias_types, declared_types, track_dirty)\n"
        lines << "  @persisted = true\n"
        lines << "  @destroyed = false\n"
        lines << "  __coerced = false\n" if cow_dirty
        lines << "  @__unloaded_columns = unloaded\n" unless unloaded.nil?
        lines << "  @__unloaded_mask = #{unloaded_mask}\n" unless unloaded_mask.nil?
        lines << "  #{missing_pk_ivar.name} = nil\n" unless missing_pk_ivar.nil?
        col_ops.each do |op|
          idx = op[0].to_i
          kind = op[1]
          target = op[2].name
          case kind
          when :int
            lines << "  __v = raw[#{idx}]; #{target} = __v.instance_of?(::Integer) ? __v : ::Db._row_int(__v)\n"
          when :int_opt
            lines << "  __v = raw[#{idx}]; #{target} = (__v.nil? || __v.instance_of?(::Integer)) ? __v : ::Db._row_int_opt(__v)\n"
          when :text
            if cow_dirty
              lines << "  __v = raw[#{idx}]; if __v.instance_of?(::String) && __v.encoding != ::Encoding::BINARY; #{target} = __v; else; #{target} = ::Db._row_text(__v); __coerced = true; end\n"
            else
              lines << "  __v = raw[#{idx}]; #{target} = (__v.instance_of?(::String) && __v.encoding != ::Encoding::BINARY) ? __v : ::Db._row_text(__v)\n"
            end
          when :text_opt
            if cow_dirty
              lines << "  __v = raw[#{idx}]; if __v.nil?; #{target} = nil; elsif __v.instance_of?(::String) && __v.encoding != ::Encoding::BINARY; #{target} = __v; else; #{target} = ::Db._row_text_opt(__v); __coerced = true; end\n"
            else
              lines << "  __v = raw[#{idx}]; #{target} = __v.nil? ? nil : ((__v.instance_of?(::String) && __v.encoding != ::Encoding::BINARY) ? __v : ::Db._row_text_opt(__v))\n"
            end
          when :bool
            lines << "  __v = raw[#{idx}]; #{target} = __v == 1 ? true : (__v == 0 ? false : ::Db._row_bool(__v))\n"
          when :bool_opt
            lines << "  __v = raw[#{idx}]; #{target} = __v.nil? ? nil : (__v == 1 ? true : (__v == 0 ? false : ::Db._row_bool_opt(__v)))\n"
          when :float
            lines << "  __v = raw[#{idx}]; #{target} = __v.instance_of?(::Float) ? __v : ::Db._row_float(__v)\n"
          when :float_opt
            lines << "  __v = raw[#{idx}]; #{target} = (__v.nil? || __v.instance_of?(::Float)) ? __v : ::Db._row_float_opt(__v)\n"
          when :decimal_opt
            lines << "  #{target} = ::Db._row_decimal_opt(raw[#{idx}], #{_rh_slot_scale(op[2]).inspect})\n"
          when :binary
            lines << "  #{target} = ::Db._row_binary(raw[#{idx}])#{cow_dirty ? '; __coerced = true' : ''}\n"
          when :binary_opt
            if cow_dirty
              lines << "  __v = raw[#{idx}]; if __v.nil?; #{target} = nil; else; #{target} = ::Db._row_binary_opt(__v); __coerced = true; end\n"
            else
              lines << "  #{target} = ::Db._row_binary_opt(raw[#{idx}])\n"
            end
          when :array_raw
            lines << "  __v = raw[#{idx}]; send(:#{target}, __v.nil? ? nil : ((__v.instance_of?(::String) && __v.encoding != ::Encoding::BINARY) ? __v : ::Db._row_text_opt(__v)))\n"
          else
            lines << "  #{target} = raw[#{idx}]\n"
          end
        end
        if alias_ops.length == 1
          aop = alias_ops[0]
          lines << "  @__rh_alias0_key = alias_names[0]\n"
          lines << "  @__rh_alias0_val = ::Db._row_value(raw[#{aop[0].to_i}], alias_types[0])\n"
        elsif !alias_ops.empty?
          lines << "  aliases = {}\n"
          alias_ops.each_with_index do |aop, j|
            lines << "  aliases[alias_names[#{j}]] = ::Db._row_value(raw[#{aop[0].to_i}], alias_types[#{j}])\n"
          end
          lines << "  @__selected_aliases = aliases\n"
        end
        unless declared_ops.empty?
          lines << "  __coerced = true\n" if cow_dirty
          declared_ops.each_with_index do |dop, k|
            lines << "  send(:#{dop[1].name}, ::Db._row_value(raw[#{dop[0].to_i}], declared_types[#{k}]))\n"
          end
        end
        lines << "  if track_dirty\n"
        if cow_dirty
          lines << "    if __coerced\n"
          lines << "      @__rh_raw_row = raw\n"
          lines << "      @__rh_raw_cols = cols\n"
          lines << "    else\n"
          lines << "      @__rh_raw_row = true\n"
          lines << "    end\n"
        elsif lazy_dirty
          lines << "    @__rh_raw_row = raw\n"
          lines << "    @__rh_raw_cols = cols\n"
        else
          lines << "    _note_hydrated\n"
        end
        lines << "    after_initialize\n" if after_init
        lines << "  end\n"
        lines << "  self\n"
        lines << "end\n"
        lines << "def self.#{batch_name}(rows, cols, unloaded, alias_names, alias_types, declared_types, track_dirty)\n"
        lines << "  n = rows.length\n"
        lines << "  return [] if n == 0\n"
        lines << "  out = ::Array.new(n)\n"
        lines << "  i = 0\n"
        lines << "  while i < n\n"
        lines << "    out[i] = allocate.#{inst_name}(rows[i], cols, unloaded, alias_names, alias_types, declared_types, track_dirty)\n"
        lines << "    i += 1\n"
        lines << "  end\n"
        lines << "  if n >= 2 && n <= ::ActiveRecord::Base::RH_BATCH_PEERS_MAX\n"
        lines << "    i = 0\n"
        lines << "    while i < n\n"
        lines << "      out[i]._rh_set_batch_peers(out)\n"
        lines << "      i += 1\n"
        lines << "    end\n"
        lines << "  end\n"
        lines << "  out\n"
        lines << "end\n"
        class_eval(lines, __FILE__, __LINE__)
        batch_name
      end
    rescue SyntaxError
      nil
    end
    private_class_method :_rh_compile_selected_hydrator

    def self._rh_hydrate_selected_instance(plan, raw, cols, track_dirty)
      rec = allocate
      rec.instance_variable_set(:@persisted, true)
      rec.instance_variable_set(:@destroyed, false)
      col_ops = plan[0]
      alias_ops = plan[1]
      unloaded = plan[2]
      declared_ops = plan[3]
      missing_pk_ivar = plan[4]
      unloaded_mask = plan[9]
      rec.instance_variable_set(:@__unloaded_columns, unloaded) unless unloaded.nil?
      rec.instance_variable_set(:@__unloaded_mask, unloaded_mask) unless unloaded_mask.nil?
      rec.instance_variable_set(missing_pk_ivar, nil) unless missing_pk_ivar.nil?
      i = 0
      n = col_ops.length
      coerced = false
      while i < n
        op = col_ops[i]
        v = raw[op[0]]
        val = case op[1]
        when :int
          v.is_a?(::Integer) ? v : ::Db._row_int(v)
        when :int_opt
          v.nil? || v.is_a?(::Integer) ? v : ::Db._row_int_opt(v)
        when :text
          if v.is_a?(::String) && v.encoding != ::Encoding::BINARY
            v
          else
            coerced = true
            ::Db._row_text(v)
          end
        when :text_opt
          if v.nil?
            nil
          elsif v.is_a?(::String) && v.encoding != ::Encoding::BINARY
            v
          else
            coerced = true
            ::Db._row_text_opt(v)
          end
        when :bool
          v == 1 ? true : (v == 0 ? false : ::Db._row_bool(v))
        when :bool_opt
          v.nil? ? nil : (v == 1 ? true : (v == 0 ? false : ::Db._row_bool_opt(v)))
        when :float
          v.is_a?(::Float) ? v : ::Db._row_float(v)
        when :float_opt
          v.nil? || v.is_a?(::Float) ? v : ::Db._row_float_opt(v)
        when :decimal_opt
          ::Db._row_decimal_opt(v, _rh_slot_scale(op[2]))
        when :binary
          coerced = true
          ::Db._row_binary(v)
        when :binary_opt
          if v.nil?
            nil
          else
            coerced = true
            ::Db._row_binary_opt(v)
          end
        when :array_raw
          rec.send(op[2], v.nil? ? nil : (v.is_a?(::String) && v.encoding != ::Encoding::BINARY ? v : ::Db._row_text_opt(v)))
          i += 1
          next
        else
          v
        end
        rec.instance_variable_set(op[2], val)
        i += 1
      end
      if alias_ops
        if alias_ops.length == 1
          aop = alias_ops[0]
          rec.instance_variable_set(:@__rh_alias0_key, aop[1])
          rec.instance_variable_set(:@__rh_alias0_val, ::Db._row_value(raw[aop[0]], aop[2]))
        else
          aliases = {}
          j = 0
          m = alias_ops.length
          while j < m
            aop = alias_ops[j]
            aliases[aop[1]] = ::Db._row_value(raw[aop[0]], aop[2])
            j += 1
          end
          rec.instance_variable_set(:@__selected_aliases, aliases)
        end
      end
      if declared_ops
        coerced = true
        k = 0
        dn = declared_ops.length
        while k < dn
          dop = declared_ops[k]
          rec.send(dop[1], ::Db._row_value(raw[dop[0]], dop[2]))
          k += 1
        end
      end
      if track_dirty
        if !coerced && respond_to?(:_rh_cow_lazy_dirty?) && _rh_cow_lazy_dirty?
          rec.instance_variable_set(:@__rh_raw_row, true)
        elsif respond_to?(:_rh_lazy_dirty_eligible?) && _rh_lazy_dirty_eligible?
          rec.instance_variable_set(:@__rh_raw_row, raw)
          rec.instance_variable_set(:@__rh_raw_cols, cols)
        else
          rec._note_hydrated
        end
        rec.after_initialize if respond_to?(:_rh_hydrate_after_initialize?) && _rh_hydrate_after_initialize?
      end
      rec
    end

    def self._rh_snapshot_from_selected_row(cols, raw)
      plan = _rh_selected_plan(cols, nil)
      _rh_hydrate_selected_instance(plan, raw, cols, false)._attributes_snapshot
    end

    def self._hydrate_selected_all(sql)
      sql_listen = defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.sql_listening?
      if sql_listen
        prev_qname = Thread.current[:__rh_sql_query_name]
        Thread.current[:__rh_sql_query_name] = _rh_load_name
      end
      listening = defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.instantiation_listening? &&
                  !Thread.current[:__rh_instantiation_batched]
      if listening
        prev = Thread.current[:__rh_instantiation_batched]
        Thread.current[:__rh_instantiation_batched] = true
        start = ActiveSupport::Notifications.monotonic_now
      end
      records = []
      begin
        if !_rh_direct_hydration_blocked? && defined?(::SqliteAdapter) && ::ActiveRecord.adapter == ::SqliteAdapter && defined?(::Db) && ::Db.respond_to?(:_fetch_rows_with_meta)
          rows, cols, types = ::Db._fetch_rows_with_meta(sql)
          unless rows.empty?
            plan = _rh_selected_plan(cols, types)
            batch_method = plan[5]
            if batch_method
              records = __send__(batch_method, rows, cols, plan[2], plan[6], plan[7], plan[8], true)
            else
              n = rows.length
              records = ::Array.new(n)
              i = 0
              while i < n
                records[i] = _rh_hydrate_selected_instance(plan, rows[i], cols, true)
                i += 1
              end
              if n >= 2 && n <= RH_BATCH_PEERS_MAX
                i = 0
                while i < n
                  records[i]._rh_set_batch_peers(records)
                  i += 1
                end
              end
            end
          end
        else
          ActiveRecord.adapter.each_row(sql) { |row| records << instantiate(row) }
        end
      ensure
        Thread.current[:__rh_instantiation_batched] = prev if listening
        Thread.current[:__rh_sql_query_name] = prev_qname if sql_listen
      end
      if listening && !records.empty?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: records.length, class_name: name }
        )
      end
      records
    end

    # Rails' `ActiveModel::Dirty` per-attribute change readers (`attribute_change_to_be_saved`
    # and `attribute_previous_change`). Per-column `<col>_change_to_be_saved` and
    # `<col>_previous_change` methods are synthesized directly by `model_to_library::schema`.
    def attribute_change_to_be_saved(attr_name)
      attribute_change(attr_name)
    end

    def attribute_previous_change(attr_name)
      saved_change_to_attribute(attr_name)
    end

    # Rails' `ActiveModel::AttributeMethods::BeforeTypeCast#read_attribute_before_type_cast`:
    # returns the raw stored ivar (`@<attr>_raw` for temporal columns, `@<attr>`
    # for serialized / rich-text columns like `ActionText::RichText#body`, or
    # `self[attr]` fallback) before type-casting wrappers like `ActionText::Content`.
    def read_attribute_before_type_cast(attr_name)
      key = attr_name.to_s
      raw_ivar = :"@#{key}_raw"
      return instance_variable_get(raw_ivar) if instance_variable_defined?(raw_ivar)
      ivar = :"@#{key}"
      return instance_variable_get(ivar) if instance_variable_defined?(ivar)
      self[key]
    end

    # Rails / turbo-rails `Turbo::Broadcastable` instance methods delegating to
    # `Turbo::StreamsChannel` (respecting `suppressing_turbo_broadcasts?`).
    def _turbo_broadcast_suppressed?
      self.class.respond_to?(:suppressing_turbo_broadcasts?) && self.class.suppressing_turbo_broadcasts?
    end
    private :_turbo_broadcast_suppressed?

    def broadcast_replace_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_replace_to(*streamables, **rendering)
    end

    def broadcast_replace_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_replace_later_to(*streamables, **rendering)
    end

    def broadcast_update_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_update_to(*streamables, **rendering)
    end

    def broadcast_update_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_update_later_to(*streamables, **rendering)
    end

    def broadcast_append_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_append_to(*streamables, **rendering)
    end

    def broadcast_append_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_append_later_to(*streamables, **rendering)
    end

    def broadcast_prepend_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_prepend_to(*streamables, **rendering)
    end

    def broadcast_prepend_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_prepend_later_to(*streamables, **rendering)
    end

    def broadcast_remove_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_remove_to(*streamables, **rendering)
    end

    def broadcast_before_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_before_to(*streamables, **rendering)
    end

    def broadcast_after_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_after_to(*streamables, **rendering)
    end

    def broadcast_action_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_action_to(*streamables, **rendering)
    end

    def broadcast_action_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_action_later_to(*streamables, **rendering)
    end

    def broadcast_render_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_render_to(*streamables, **rendering)
    end

    def broadcast_render_later_to(*streamables, **rendering)
      return nil if _turbo_broadcast_suppressed? || !defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_render_later_to(*streamables, **rendering)
    end

    def _default_broadcast_target_options(rendering)
      return rendering if rendering.key?(:target) || rendering.key?(:targets)
      target = defined?(::ActionView::ViewHelpers) ? ::ActionView::ViewHelpers.dom_id(self) : "#{self.class.name.downcase}_#{id}"
      rendering.merge(target: target)
    end
    private :_default_broadcast_target_options

    def broadcast_replace(**rendering)
      broadcast_replace_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_replace_later(**rendering)
      broadcast_replace_later_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_update(**rendering)
      broadcast_update_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_update_later(**rendering)
      broadcast_update_later_to(self, **_default_broadcast_target_options(rendering))
    end

    def broadcast_remove(**rendering)
      broadcast_remove_to(self, **_default_broadcast_target_options(rendering))
    end

    # Rails' `ActiveRecord::AttributeMethods#values_at(*methods)`: returns an
    # Array of values read via each attribute/method name in order.
    def values_at(*methods)
      methods.flatten.map { |method| public_send(method) }
    end

    # Rails' `ActiveRecord::Transactions#transaction` instance delegate
    # (`board.transaction { ... }` -> `Board.transaction { ... }`).
    def transaction(isolation: nil, requires_new: nil, joinable: true, &block)
      self.class.transaction(isolation: isolation, requires_new: requires_new, joinable: joinable, &block)
    end

    # Rails' `ActiveRecord::Inheritance::ClassMethods#polymorphic_name`: the
    # base class name stored in polymorphic `*_type` columns.
    def self.polymorphic_name
      respond_to?(:base_class) ? base_class.name : name
    end

    # Rails' `ActiveRecord::Base#association(name)` for preloaded-state inspection
    # (`record.association(:items).loaded?`, `.target`, `.reader`, `.reset`), backed
    # by the `@<name>_loaded`/`@<name>_cache` or `@__rich_text_<attr>*` slots emitted
    # by model lowering. Direct `_rh_assoc_*` helpers avoid allocating an
    # `AssociationProxy` on hot chained calls while preserving exact slot semantics.
    def association(name)
      ActiveRecord::Associations::AssociationProxy.new(self, name)
    end

    def _rh_assoc_loaded?(name)
      slots = self.class._rh_assoc_proxy_slots(name)
      !!instance_variable_get(slots[0])
    end

    def _rh_assoc_target(name)
      slots = self.class._rh_assoc_proxy_slots(name)
      if instance_variable_get(slots[0])
        val = instance_variable_get(slots[1])
        if val.nil? && (lazy = slots[3])
          return send(lazy)
        end
        return val
      end
      if !slots[0].name.start_with?("@__rich_text_") &&
         self.class.respond_to?(:reflect_on_association) &&
         (refl = self.class.reflect_on_association(slots[2].to_sym)) &&
         (refl.macro == :has_many || refl.macro == :has_and_belongs_to_many)
        held_iv = :"@__held_#{slots[2]}"
        held = instance_variable_get(held_iv)
        return held if held.is_a?(Array)
        return instance_variable_set(held_iv, [])
      end
      nil
    end

    def _rh_assoc_set_target(name, value)
      slots = self.class._rh_assoc_proxy_slots(name)
      instance_variable_set(slots[1], value)
      instance_variable_set(slots[0], true)
      held_iv = slots[0].name.start_with?("@__rich_text_") ? nil : :"@__held_#{slots[2]}"
      if held_iv && instance_variable_defined?(held_iv)
        held = instance_variable_get(held_iv)
        if held.is_a?(Array) && value.is_a?(Array)
          unless value.equal?(held)
            keep_ids = {}
            value.each { |v| keep_ids[v.object_id] = true }
            kept = held.select { |h| keep_ids[h.object_id] }
            instance_variable_set(held_iv, kept.empty? ? nil : kept)
          end
        else
          instance_variable_set(held_iv, nil)
        end
      end
      if (ac = ::Fiber[:__rh_assoc_cache]) && (sub = ac[self])
        sub.delete(name.is_a?(Symbol) ? name : name.to_sym)
      end
      value
    end

    def _rh_assoc_reset(name)
      slots = self.class._rh_assoc_proxy_slots(name)
      instance_variable_set(slots[0], false)
      instance_variable_set(slots[1], nil)
      held_iv = slots[0].name.start_with?("@__rich_text_") ? nil : :"@__held_#{slots[2]}"
      instance_variable_set(held_iv, nil) if held_iv && instance_variable_defined?(held_iv)
      if (ac = ::Fiber[:__rh_assoc_cache]) && (sub = ac[self])
        sub.delete(name.is_a?(Symbol) ? name : name.to_sym)
      end
      _rh_set_batch_peers(nil)
      nil
    end

    def _rh_assoc_reader(name)
      slots = self.class._rh_assoc_proxy_slots(name)
      res = public_send(slots[2])
      res.respond_to?(:_load) ? res._load : res
    end

    # Turbo::Broadcastable instance helpers delegating to `Turbo::StreamsChannel`.
    def broadcast_refresh(**attributes)
      broadcast_refresh_to(self, **attributes)
    end

    def broadcast_refresh_later(**attributes)
      broadcast_refresh_later_to(self, **attributes)
    end

    def broadcast_refresh_to(*streamables, **attributes)
      return nil unless defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_refresh_to(*streamables, **attributes)
    end

    def broadcast_refresh_later_to(*streamables, **attributes)
      return nil unless defined?(::Turbo::StreamsChannel)
      ::Turbo::StreamsChannel.broadcast_refresh_later_to(*streamables, **attributes)
    end

    # Rails / turbo-rails `Turbo::Broadcastable::ClassMethods#suppressing_turbo_broadcasts`:
    # yields while suppressing model turbo broadcasts on the current thread.
    def self.suppressing_turbo_broadcasts(&block)
      return unless block_given?
      prev = Thread.current[:__rh_suppressing_turbo_broadcasts]
      Thread.current[:__rh_suppressing_turbo_broadcasts] = true
      yield
    ensure
      Thread.current[:__rh_suppressing_turbo_broadcasts] = prev
    end

    def self.suppressing_turbo_broadcasts?
      Thread.current[:__rh_suppressing_turbo_broadcasts] == true
    end

    # Parse stored String values for temporal (`Time` / `Date`) columns when
    # returned by Dirty readers (`attribute_in_database`, `attribute_before_last_save`,
    # `attribute_previously_was`, `saved_change_to_attribute`), matching column readers.
    def _cast_dirty_temporal(name, val)
      return val unless val.is_a?(String)
      sym = name.to_sym
      if self.class.schema_time_columns.include?(sym)
        ActiveSupport.present_db(ActiveSupport.parse_db_time(val))
      elsif self.class.respond_to?(:schema_date_columns) && self.class.schema_date_columns.include?(sym)
        ActiveSupport.parse_db_date(val)
      else
        val
      end
    end
    private :_cast_dirty_temporal

    # Rails' `attribute_in_database`: parse temporal columns' stored timestamp/date
    # strings into zoned `Time` / `Date` objects, matching `#slice` and column readers.
    def attribute_in_database(name)
      _cast_dirty_temporal(name, attribute_was(name.to_s))
    end

    if method_defined?(:attribute_previously_was)
      alias_method :_shared_attribute_previously_was, :attribute_previously_was

      def attribute_previously_was(name)
        _cast_dirty_temporal(name, _shared_attribute_previously_was(name.to_s))
      end
    end

    if method_defined?(:saved_change_to_attribute)
      alias_method :_shared_saved_change_to_attribute, :saved_change_to_attribute

      def saved_change_to_attribute(name)
        pair = _shared_saved_change_to_attribute(name.to_s)
        return nil if pair.nil?
        [_cast_dirty_temporal(name, pair[0]), _cast_dirty_temporal(name, pair[1])]
      end
    end

    # Rails' `ignored_columns` filtering for CRuby schema reflection
    # (`column_names`, `columns`, `columns_hash`). Kept on the CRuby overlay so
    # shared `runtime/ruby/active_record/connection.rb` keeps its zero-delta
    # inference baseline.
    def self.ignored_columns
      []
    end

    class << self
      alias_method :_shared_column_names, :column_names
      alias_method :_shared_columns_hash, :columns_hash
    end

    def self.column_names
      ignored = ignored_columns
      reset = @__cruby_column_names_reset ||
        (respond_to?(:__cruby_table_reset?) && respond_to?(:table_name) && __cruby_table_reset?(table_name))
      if !reset && respond_to?(:schema_columns) && method(:schema_columns).owner != ActiveRecord::Base.singleton_class && !(cols = schema_columns).empty?
        names = (@__cruby_schema_column_names ||= cols.map(&:to_s).freeze)
        return ignored.empty? ? names : names.reject { |name| ignored.include?(name) }.freeze
      end
      names = _shared_column_names
      ignored.empty? ? names : names.reject { |name| ignored.include?(name) }
    end

    def self.columns_hash
      ignored = ignored_columns
      cols = _shared_columns_hash
      ignored.empty? ? cols : cols.reject { |name, _col| ignored.include?(name) }
    end

    def self.columns
      columns_hash.values
    end

    # Rails' new-record dirty baseline: compare unsaved records against their
    # schema column defaults instead of `nil` so boolean/integer/string column
    # defaults (`false`, `0`, `"web"`) are not reported as pending changes on a
    # freshly initialized record. Un-defaulted NOT NULL string/timestamp columns
    # initialized to `""` stay unreported while `""` and report `[nil, value]`
    # once assigned a non-empty value.
    #
    # Never run `after_initialize` or a custom user `initialize` on the phantom
    # snapshot record: synthesized constructors with `after_initialize` accept
    # `(EMPTY_ATTRS, true)` (`defer_initialize_callbacks`) to populate schema and
    # `attribute` defaults while skipping initialization callbacks.
    def self._new_record_defaults_snapshot
      @_new_record_defaults_snapshot ||= begin
        init_params = instance_method(:initialize).parameters
        if init_params.length >= 2 && init_params[1][1] == :defer_initialize_callbacks
          obj = allocate
          obj.send(:initialize, ActiveRecord::Base::EMPTY_ATTRS, true)
          obj.attributes.freeze
        elsif init_params == [[:opt, :attrs]]
          obj = allocate
          obj.define_singleton_method(:after_initialize) { nil }
          obj.send(:initialize, ActiveRecord::Base::EMPTY_ATTRS)
          obj.attributes.freeze
        else
          ActiveRecord::Base::EMPTY_ATTRS
        end
      rescue StandardError
        ActiveRecord::Base::EMPTY_ATTRS
      end
    end

    SCALAR_DIRTY_KINDS = {
      int: true,
      int_opt: true,
      bool: true,
      bool_opt: true,
      float: true,
      float_opt: true,
    }.freeze

    def self._rh_default_changes_to_save?
      epoch = ActiveRecord::Base._rh_prepend_epoch
      return @_rh_default_cts if @_rh_default_cts_epoch == epoch && !@_rh_default_cts.nil?
      @_rh_default_cts_epoch = epoch
      @_rh_default_cts = instance_method(:changes_to_save).owner.equal?(ActiveRecord::Base)
    end

    def self._rh_scalar_dirty_specs
      epoch = ActiveRecord::Base._rh_prepend_epoch
      return @_rh_scalar_dirty_specs if @_rh_scalar_dirty_epoch == epoch && !@_rh_scalar_dirty_specs.nil?
      @_rh_scalar_dirty_epoch = epoch
      return @_rh_scalar_dirty_specs = false unless _rh_default_changes_to_save?
      unless respond_to?(:_rh_hydrate_specs) && respond_to?(:schema_columns) &&
             respond_to?(:_rh_direct_hydration_owner) && equal?(_rh_direct_hydration_owner)
        return @_rh_scalar_dirty_specs = false
      end
      return @_rh_scalar_dirty_specs = false if respond_to?(:_rh_direct_hydration_blocked?) && _rh_direct_hydration_blocked?
      specs = _rh_hydrate_specs
      coded = respond_to?(:schema_coded_columns) ? schema_coded_columns : nil
      api_cast = respond_to?(:schema_attribute_api_casting_names) ? schema_attribute_api_casting_names : nil
      enums = schema_enum_columns
      col_types = respond_to?(:schema_column_types) ? schema_column_types : nil
      out = {}
      schema_columns.each_with_index do |col_sym, idx|
        col_str = col_sym.to_s
        spec = specs[col_str]
        next if spec.nil?
        kind = spec[0]
        next unless SCALAR_DIRTY_KINDS.key?(kind)
        next if coded && coded.include?(col_sym)
        next if api_cast && api_cast.include?(col_sym)
        next if enums.include?(col_sym)
        if col_types
          ct = col_types[col_sym]
          next if ct == :json || ct == :jsonb || ct == :hstore || ct == :binary || ct == :decimal
        end
        out[col_str] = [idx, kind, spec[1], col_sym].freeze
      end
      @_rh_scalar_dirty_specs = out.empty? ? false : out.freeze
    end

    def _rh_decode_scalar_cell(raw_val, kind)
      case kind
      when :int
        raw_val.instance_of?(::Integer) ? raw_val : ::Db._row_int(raw_val)
      when :int_opt
        (raw_val.nil? || raw_val.instance_of?(::Integer)) ? raw_val : ::Db._row_int_opt(raw_val)
      when :bool
        raw_val == 1 ? true : (raw_val == 0 ? false : ::Db._row_bool(raw_val))
      when :bool_opt
        raw_val.nil? ? nil : (raw_val == 1 ? true : (raw_val == 0 ? false : ::Db._row_bool_opt(raw_val)))
      when :float
        raw_val.instance_of?(::Float) ? raw_val : ::Db._row_float(raw_val)
      when :float_opt
        (raw_val.nil? || raw_val.instance_of?(::Float)) ? raw_val : ::Db._row_float_opt(raw_val)
      else
        raw_val
      end
    end
    private :_rh_decode_scalar_cell

    def singleton_method_added(name)
      @__rh_has_singleton_override = true if (name == :attributes || name == :changes_to_save) && !frozen?
      super
    end

    def singleton_class
      @__rh_has_singleton_override = true unless frozen?
      super
    end

    def changed?
      if @__rh_raw_row.equal?(true) && @__touched_updated_at.nil? && @__forced_changes.nil? &&
         @__rh_has_singleton_override.nil? &&
         !respond_to?(:_rh_cow_dirty_baseline) && !self.class._rh_direct_hydration_blocked? &&
         self.class._rh_default_changes_to_save?
        return false
      end
      !changes_to_save.empty?
    end

    def attribute_changed?(name, from: DIRTY_UNSET, to: DIRTY_UNSET)
      key = name.to_s
      if from.equal?(DIRTY_UNSET) && to.equal?(DIRTY_UNSET)
        forced = @__forced_changes
        return true if !forced.nil? && forced.include?(key)
        if @__rh_has_singleton_override.nil? && self.class._rh_default_changes_to_save?
          cow_clean = @__rh_raw_row.equal?(true) && @__touched_updated_at.nil? && forced.nil? && !self.class._rh_direct_hydration_blocked?
          return false if cow_clean && !respond_to?(:_rh_cow_dirty_baseline)
          specs = self.class._rh_scalar_dirty_specs
          if specs && (entry = specs[key])
            return false if cow_clean
            unloaded = @__unloaded_columns
            if unloaded.nil? || !unloaded.include?(entry[3])
              base = @__last_saved_attributes
              if !base.nil?
                return base[key] != instance_variable_get(entry[2]) if base.key?(key)
              elsif @__rh_raw_cols.nil? && @__rh_raw_row.is_a?(::Array)
                prev = _rh_decode_scalar_cell(@__rh_raw_row[entry[0]], entry[1])
                return prev != instance_variable_get(entry[2])
              end
            end
          end
        end
        return changes_to_save.key?(key)
      end
      changes = changes_to_save
      return false unless changes.key?(key)
      pair = changes[key]
      return false unless pair.is_a?(Array)
      # The stored text, or the Time or Date `attribute_was` reads it as.
      cast = _cast_dirty_pairs({ key => pair })[key]
      return false if !from.equal?(DIRTY_UNSET) && pair[0] != from && cast[0] != from
      return false if !to.equal?(DIRTY_UNSET) && pair[1] != to && cast[1] != to
      true
    end

    def changes_to_save
      if @__rh_raw_row.equal?(true) && @__touched_updated_at.nil? && @__forced_changes.nil? &&
         @__rh_has_singleton_override.nil? &&
         !respond_to?(:_rh_cow_dirty_baseline) && !self.class._rh_direct_hydration_blocked?
        return {}
      end
      previous = _dirty_baseline
      defaults = previous.nil? ? self.class._new_record_defaults_snapshot : nil
      touched = @__touched_updated_at
      forced = @__forced_changes
      changes = {}
      attributes.each do |key, value|
        if previous.nil?
          default_val = defaults.key?(key) ? defaults[key] : nil
          if default_val == ""
            if !value.nil? && value != ""
              changes[key] = [nil, value]
            elsif !forced.nil? && forced.include?(key)
              changes[key] = [nil, value]
            end
          else
            prev = default_val
            prev = touched if key == "updated_at" && !touched.nil?
            changes[key] = [prev, value] if prev != value || (!forced.nil? && forced.include?(key))
          end
        else
          prev = previous[key]
          prev = prev.decode if defined?(RoundhouseJsonColumn::RawBaseline) && prev.is_a?(RoundhouseJsonColumn::RawBaseline)
          prev = touched if key == "updated_at" && !touched.nil?
          changes[key] = [prev, value] if prev != value || (!forced.nil? && forced.include?(key))
        end
      end
      changes
    end

    def __track_saved_changes(was_new)
      previous = _dirty_baseline
      current = attributes
      forced = @__forced_changes
      changes = {}
      has_raw_baseline = defined?(RoundhouseJsonColumn::RawBaseline)
      current.each do |key, value|
        prev = previous.nil? ? nil : previous[key]
        prev = prev.decode if has_raw_baseline && prev.is_a?(RoundhouseJsonColumn::RawBaseline)
        changes[key] = [prev, value] if prev != value || (!forced.nil? && forced.include?(key))
      end
      @__before_last_save = previous
      @__last_saved_attributes = _attributes_snapshot
      _reread_held_columns
      @__rh_raw_row = nil
      @__rh_raw_cols = nil
      @__touched_updated_at = nil
      @__unloaded_writes = nil
      @__forced_changes = nil
      @saved_changes = changes
      @id_previously_changed = was_new
      nil
    end

    def attribute_previously_was(name)
      key = name.to_s
      pair = saved_changes[key]
      before = _before_last_save
      value = pair.nil? ? (before.nil? ? nil : before[key]) : pair[0]
      value = value.decode if defined?(RoundhouseJsonColumn::RawBaseline) && value.is_a?(RoundhouseJsonColumn::RawBaseline)
      _cast_dirty_temporal(key, value.is_a?(Array) || value.is_a?(String) ? value.dup : value)
    end

    def attribute_was(name)
      key = name.to_s
      if @__rh_has_singleton_override.nil? && self.class._rh_default_changes_to_save?
        previous = _dirty_baseline
        if previous.nil?
          defaults = self.class._new_record_defaults_snapshot
          if defaults.key?(key)
            val = defaults[key]
            if val == ""
              cur = self[key]
              val = (!cur.nil? && cur != "") || (!@__forced_changes.nil? && @__forced_changes.include?(key)) ? nil : cur
            end
            val = @__touched_updated_at if key == "updated_at" && !@__touched_updated_at.nil?
            return _cast_dirty_temporal(key, val)
          end
        elsif previous.key?(key)
          prev = previous[key]
          prev = prev.decode if defined?(RoundhouseJsonColumn::RawBaseline) && prev.is_a?(RoundhouseJsonColumn::RawBaseline)
          prev = @__touched_updated_at if key == "updated_at" && !@__touched_updated_at.nil?
          return _cast_dirty_temporal(key, prev)
        end
      end
      pair = changes_to_save[key]
      _cast_dirty_temporal(key, pair.nil? ? attributes[key] : pair[0])
    end

    # Schema column defaults read directly on the raw DB handle (avoiding SQL
    # notification pollution) so newly created records diff `saved_changes`
    # against the table's defaults, matching Rails' ActiveRecord::Dirty.
    def self._rh_column_defaults
      return @__rh_column_defaults if instance_variable_defined?(:@__rh_column_defaults) && !@__rh_column_defaults.nil?
      return {} unless respond_to?(:table_name) && table_name && !table_name.empty?
      return {} unless defined?(Db)

      conn = ActiveRecord::Base.connection
      pg = conn.respond_to?(:postgresql_adapter?) && conn.postgresql_adapter?
      col_rows = if pg
        return {} unless Db.respond_to?(:current_conn)
        pg_conn = Db.current_conn
        return {} if pg_conn.nil?
        raw_pg = pg_conn.client
        return {} if raw_pg.nil?
        # Do not issue a catalog query on an aborted PG transaction.
        return {} if defined?(PG::PQTRANS_INERROR) && raw_pg.respond_to?(:transaction_status) && raw_pg.transaction_status == PG::PQTRANS_INERROR
        sql = "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), " \
              "pg_catalog.pg_get_expr(ad.adbin, ad.adrelid) " \
              "FROM pg_catalog.pg_attribute a " \
              "JOIN pg_catalog.pg_class c ON a.attrelid = c.oid " \
              "JOIN pg_catalog.pg_namespace n ON c.relnamespace = n.oid " \
              "LEFT JOIN pg_catalog.pg_attrdef ad ON a.attrelid = ad.adrelid AND a.attnum = ad.adnum " \
              "WHERE #{conn.pg_table_filter(table_name)} AND a.attnum > 0 AND NOT a.attisdropped " \
              "ORDER BY a.attnum"
        res = raw_pg.exec(sql)
        extracted = []
        begin
          res.ntuples.times do |i|
            extracted << [res.getvalue(i, 0), res.getvalue(i, 1), res.getvalue(i, 2)]
          end
        ensure
          res.clear if res.respond_to?(:clear)
        end
        extracted
      else
        return {} unless Db.respond_to?(:current_dbh)
        dbh = Db.current_dbh
        return {} if dbh.nil?
        quoted = conn.quote(table_name.to_s)
        dbh.execute("PRAGMA table_info(#{quoted})").map { |row| [row[1], row[2], row[4]] }
      end

      col_types = respond_to?(:schema_column_types) ? schema_column_types : {}
      json_cols = respond_to?(:schema_json_coder_columns) ? schema_json_coder_columns : []
      defaults = {}
      col_rows.each do |col_raw, type_raw, raw|
        col = col_raw.to_s
        next if raw.nil?
        unquoted = if pg
          ActiveRecord::Connection.parse_pg_column_default(raw)
        else
          raw_s = raw.to_s.strip
          next if raw_s.upcase == "NULL"
          if raw_s.length >= 2 && ((raw_s.start_with?("'") && raw_s.end_with?("'")) || (raw_s.start_with?('"') && raw_s.end_with?('"')))
            raw_s[1..-2].gsub("''", "'")
          else
            raw_s
          end
        end
        next if unquoted.nil?
        col_sym = col.to_sym
        ctype = col_types[col_sym]
        sql_type = type_raw.to_s.downcase
        val = if sql_type.end_with?("[]")
          unquoted == "{}" ? [] : next
        elsif ctype == :hstore || sql_type == "hstore" || sql_type.end_with?(".hstore")
          begin
            RoundhouseJsonColumn.load_hstore(unquoted)
          rescue ArgumentError
            unquoted
          end
        elsif ctype == :boolean || sql_type.include?("bool")
          !%w[0 false f off no].include?(unquoted.downcase)
        elsif ctype == :integer || sql_type.include?("int")
          unquoted.to_i
        elsif ctype == :float || ctype == :decimal || sql_type.include?("real") || sql_type.include?("float") || sql_type.include?("dec") || sql_type.include?("numeric") || sql_type.include?("double")
          unquoted.to_f
        elsif ctype == :json || json_cols.include?(col_sym) || sql_type.include?("json")
          begin
            JSON.parse(unquoted)
          rescue StandardError
            unquoted
          end
        else
          unquoted
        end
        defaults[col] = val
      end
      @__rh_column_defaults = defaults
    rescue StandardError
      {}
    end

    # Bulk-insert / upsert SQL serialization: pass Arrays, Hashes and `ActionController::Parameters` through
    # `encode_written` first (for PG array and hstore columns), a String through the column's type as the
    # shared body does, then JSON-encode remaining Hash/Array values (JSON /
    # `serialize ..., coder: JSON` columns) so `insert_all` writes valid JSON
    # instead of Ruby's `Hash#to_s` / `Array#to_s`.
    def self._written_sql(column, value)
      return value.to_s if value.is_a?(Arel::Nodes::SqlLiteral)
      value = encode_written(column, value) if value.is_a?(Array) || value.is_a?(Hash) || value.respond_to?(:to_unsafe_h)
      scale = schema_decimal_scales[column.to_sym]
      return ActiveRecord.adapter.escape_value(ActiveSupport.cast_decimal_to_scale(value, scale)) unless scale.nil? || value.nil?
      return _written_text_sql(column.to_sym, value) if value.is_a?(String)
      return ActiveRecord.adapter.escape_value(JSON.generate(value)) if (value.is_a?(Hash) || value.is_a?(Array)) && !schema_integer_query_limits.key?(column.to_sym)
      ActiveRecord.adapter.escape_value(_cast_written(column.to_sym, value))
    end

    # Rails' `ActiveModel::Naming#model_name`: instance delegator to the class's
    # `model_name`, used by form helpers, polymorphic routes, and presenters.
    def model_name
      self.class.model_name
    end
  end

  class Connection
    # Rails' `DatabaseStatements#exec_query(sql, name = "SQL", binds = [], ...)`:
    # accept the optional log name and bind array, substituting binds through
    # `ActiveRecord::Base.sanitize_sql` when present.
    def exec_query(sql, _name = "SQL", binds = [], **_opts)
      query_sql = if binds.nil? || (binds.respond_to?(:empty?) && binds.empty?)
        sql
      else
        values = binds.map do |bind|
          if bind.respond_to?(:value_for_database)
            bind.value_for_database
          elsif bind.respond_to?(:value)
            bind.value
          else
            bind
          end
        end
        sql_s = sql.to_s
        unless values.length == 1 && values[0].is_a?(Hash)
          placeholders = sql_s.gsub(/'(?:''|[^'])*'|"(?:""|[^"])*"/, "").count("?")
          if placeholders != values.length
            raise ActiveRecord::StatementInvalid, "wrong number of bind variables (#{values.length} for #{placeholders}) in: #{sql_s}"
          end
        end
        ActiveRecord::Base.sanitize_sql([sql_s] + values)
      end
      execute(query_sql)
    end

    def select_values(sql, _name = nil)
      select_rows(sql).map(&:first)
    end

    def quoted_true
      "1"
    end

    def quoted_false
      "0"
    end
  end

  class Result
    def self._from_positional(columns, positional_rows, affected_rows = -1)
      hash_rows = positional_rows.map do |r|
        h = {}
        columns.each_with_index { |c, idx| h[c] = r[idx] }
        h
      end
      res = new(hash_rows, affected_rows, columns)
      res.instance_variable_set(:@__rh_positional_rows, positional_rows)
      res
    end

    alias_method :_shared_columns, :columns
    alias_method :_shared_rows, :rows

    def columns
      @__rh_positional_rows && !@columns.nil? ? @columns : _shared_columns
    end

    def rows
      @__rh_positional_rows || _shared_rows
    end

    def length
      @rows.length
    end
  end

  class RecordInvalid
    def initialize(record = nil)
      @record = record
      msg = if record.nil?
        "Validation failed"
      elsif record.respond_to?(:errors)
        errs = record.errors.respond_to?(:full_messages) ? record.errors.full_messages : record.errors
        joined = Array(errs).join(", ")
        if defined?(::I18n) && ::I18n.respond_to?(:translate_runtime)
          loc = ::I18n.locale.to_s
          leaves = ::I18n.respond_to?(:runtime_leaves) ? ::I18n.runtime_leaves : {}
          key = nil
          if leaves.key?("#{loc}.activerecord.errors.messages.record_invalid")
            key = "activerecord.errors.messages.record_invalid"
          elsif leaves.key?("#{loc}.errors.messages.record_invalid")
            key = "errors.messages.record_invalid"
          elsif ::I18n.respond_to?(:exists?)
            if ::I18n.exists?("activerecord.errors.messages.record_invalid", loc)
              key = "activerecord.errors.messages.record_invalid"
            elsif ::I18n.exists?("errors.messages.record_invalid", loc)
              key = "errors.messages.record_invalid"
            end
          end
          if key
            ::I18n.translate_runtime(key, { errors: joined }, "", false, false)
          else
            "Validation failed: #{joined}"
          end
        else
          "Validation failed: #{joined}"
        end
      else
        "Validation failed"
      end
      super(msg)
    end
  end

  # Support `update_columns` for columns added dynamically at runtime (e.g.
  # via `connection.add_column` + `reset_column_information` in migration tests)
  # that are not in the statically generated schema column list.
  module UpdateColumnsDynamicFallback
    def update_columns(attrs)
      return super unless attrs.is_a?(Hash) && !attrs.empty?
      static_cols = self.class.respond_to?(:schema_columns) ? self.class.schema_columns : nil
      return super if static_cols.nil?

      static_attrs = {}
      dynamic_attrs = {}
      live_cols = nil
      attrs.each do |k, v|
        sym = k.to_sym
        if static_cols.include?(sym)
          static_attrs[k] = v
        elsif sym == :touch
          live_cols ||= self.class.respond_to?(:column_names) ? self.class.column_names : []
          if live_cols.include?("touch")
            dynamic_attrs["touch"] = v
          else
            static_attrs[k] = v
          end
        else
          dynamic_attrs[k.to_s] = v
        end
      end
      return super if dynamic_attrs.empty?

      raise ActiveRecord::ActiveRecordError, "cannot update a new record" if new_record?
      _raise_readonly_record_error if respond_to?(:readonly?) && readonly?
      live_cols ||= self.class.respond_to?(:column_names) ? self.class.column_names : []
      dynamic_attrs.each_key do |col|
        unless live_cols.include?(col)
          raise ActiveRecord::StatementInvalid, "no such column: #{col}"
        end
      end

      adapter = ActiveRecord.adapter
      table_sql = self.class._table_sql
      pk_col = adapter.quote_column_name(self.class.primary_key.to_s)
      assignments = dynamic_attrs.map do |col, val|
        qcol = adapter.quote_column_name(col)
        qval = if val.nil?
          "NULL"
        elsif val == true
          "1"
        elsif val == false
          "0"
        elsif val.is_a?(Integer) || val.is_a?(Float)
          val.to_s
        elsif val.is_a?(Time)
          Db.escape_string(ActiveSupport.format_db_time(val))
        elsif defined?(Date) && val.is_a?(Date)
          Db.escape_string(val.iso8601)
        else
          Db.escape_string(val.to_s)
        end
        "#{qcol} = #{qval}"
      end
      pk_val = id.is_a?(Integer) ? id.to_s : Db.escape_string(id.to_s)
      sql = "UPDATE #{table_sql} SET #{assignments.join(", ")} WHERE #{pk_col} = #{pk_val}"
      if static_attrs.empty?
        Db.exec(sql)
      else
        self.class.transaction(requires_new: true) do
          super(static_attrs)
          Db.exec(sql)
        end
      end
      true
    end
  end
  Base.prepend(UpdateColumnsDynamicFallback)

  # Dynamic selected aliases: `relation.select("cards.*", "#{EXPR} AS alias")`
  # on a dynamic relation receiver cannot always be harvested statically at
  # ingest time. Retain the raw row whenever it carries any key beyond the
  # model's schema columns and expose those aliases through `has_attribute?`,
  # `[]` (synthesized fallback), `method_missing`, and `respond_to_missing?`.
  # Also clears retained aliases on `_note_reloaded` and aligns `respond_to?`
  # for statically synthesized selected-alias readers (`RH_SELECTED_ALIAS_READERS`).
  module DynamicSelectedAliases
    def _note_unloaded(row)
      klass = self.class
      col_set = klass.instance_variable_get(:@__cruby_schema_col_set)
      non_pk_pairs = klass.instance_variable_get(:@__cruby_schema_non_pk_pairs)
      if col_set.nil? || non_pk_pairs.nil?
        schema = klass.schema_columns
        pk = klass.primary_key
        col_set = {}
        non_pk_pairs = []
        schema.each do |c|
          s = c.to_s.freeze
          col_set[s] = true
          non_pk_pairs << [c, s].freeze unless s == pk
        end
        col_set.freeze
        non_pk_pairs.freeze
        klass.instance_variable_set(:@__cruby_schema_col_set, col_set)
        klass.instance_variable_set(:@__cruby_schema_non_pk_pairs, non_pk_pairs)
      end

      missing = nil
      mask = 0
      col_bits = klass._rh_schema_column_bits
      non_pk_pairs.each do |pair|
        unless row.key?(pair[1])
          c = pair[0]
          (missing ||= {})[c] = true
          if (bit = col_bits[c])
            mask |= bit
          end
        end
      end
      @__unloaded_columns = missing
      @__unloaded_mask = mask == 0 ? nil : mask

      @__selected_aliases = nil
      @__rh_alias0_key = nil
      @__rh_alias0_val = nil
      row.each_key do |k|
        unless col_set.key?(k)
          @__selected_aliases = row
          break
        end
      end
      nil
    end

    def _note_reloaded
      @__selected_aliases = nil
      @__rh_alias0_key = nil
      @__rh_alias0_val = nil
      _rh_set_batch_peers(nil)
      if (ac = ::Fiber[:__rh_assoc_cache])
        ac.delete(self)
      end
      @__unloaded_mask = nil
      super
    end

    def has_attribute?(name)
      sym = name.is_a?(Symbol) ? name : name.to_sym
      klass = self.class
      return true if klass._rh_schema_attr_api_set.key?(sym)
      bits = klass._rh_schema_column_bits
      if !bits.empty?
        if (bit = bits[sym])
          mask = @__unloaded_mask
          return true if mask.nil? || (mask & bit) == 0
        end
      elsif klass._rh_schema_column_set.key?(sym)
        unloaded = @__unloaded_columns
        return true if unloaded.nil? || !unloaded.include?(sym)
      end
      key = name.is_a?(Symbol) ? name.name : name.to_s
      return true if @__rh_alias0_key == key
      selected = @__selected_aliases
      return false if selected.nil?
      selected.key?(key)
    end

    def respond_to?(name, include_all = false)
      if self.class.respond_to?(:_rh_selected_alias_reader?)
        key = name.is_a?(Symbol) ? name.name : name.to_s
        if self.class._rh_selected_alias_reader?(key)
          return true if @__rh_alias0_key == key
          selected = @__selected_aliases
          return !selected.nil? && selected.key?(key)
        end
      end
      super
    end

    def method_missing(name, *args, &block)
      if args.empty? && block.nil?
        key = name.is_a?(Symbol) ? name.name : name.to_s
        return @__rh_alias0_val if @__rh_alias0_key == key
        selected = @__selected_aliases
        unless selected.nil?
          return selected[key] if selected.key?(key)
        end
      end
      super
    end

    def respond_to_missing?(name, include_private = false)
      key = name.is_a?(Symbol) ? name.name : name.to_s
      return true if @__rh_alias0_key == key
      selected = @__selected_aliases
      (!selected.nil? && selected.key?(key)) || super
    end
  end
  Base.prepend(DynamicSelectedAliases)

  # Rails' `ActiveRecord::ConnectionAdapters::DatabaseStatements#delete(sql)`:
  # execute a DELETE statement and return the affected row count.
  if const_defined?(:Connection)
    class Connection
      def delete(sql, _name = nil, _binds = [])
        Db.exec(sql.to_s)
        Db.changes
      end unless method_defined?(:delete)
    end
  end

  module Associations
    class AssociationProxy
      def initialize(owner, name)
        @owner = owner
        slots = owner.class._rh_assoc_proxy_slots(name)
        @loaded_ivar = slots[0]
        @cache_ivar = slots[1]
        @reader_name = slots[2]
        @lazy_cache_reader = slots[3]
        @held_ivar = @loaded_ivar.to_s.start_with?("@__rich_text_") ? nil : :"@__held_#{@reader_name}"
      end

      def loaded?
        !!@owner.instance_variable_get(@loaded_ivar)
      end

      def target
        if loaded?
          val = @owner.instance_variable_get(@cache_ivar)
          if val.nil? && @lazy_cache_reader
            return @owner.send(@lazy_cache_reader)
          end
          return val
        end
        if @held_ivar &&
           @owner.class.respond_to?(:reflect_on_association) &&
           (refl = @owner.class.reflect_on_association(@reader_name.to_sym)) &&
           (refl.macro == :has_many || refl.macro == :has_and_belongs_to_many)
          held = @owner.instance_variable_get(@held_ivar)
          return held if held.is_a?(Array)
          return @owner.instance_variable_set(@held_ivar, [])
        end
        nil
      end

      def target=(value)
        @owner.instance_variable_set(@cache_ivar, value)
        @owner.instance_variable_set(@loaded_ivar, true)
        if @held_ivar && @owner.instance_variable_defined?(@held_ivar)
          held = @owner.instance_variable_get(@held_ivar)
          if held.is_a?(Array) && value.is_a?(Array)
            unless value.equal?(held)
              keep_ids = {}
              value.each { |v| keep_ids[v.object_id] = true }
              kept = held.select { |h| keep_ids[h.object_id] }
              @owner.instance_variable_set(@held_ivar, kept.empty? ? nil : kept)
            end
          else
            @owner.instance_variable_set(@held_ivar, nil)
          end
        end
      end

      def reader
        res = @owner.public_send(@reader_name)
        res.respond_to?(:_load) ? res._load : res
      end

      def reset
        @owner.instance_variable_set(@loaded_ivar, false)
        @owner.instance_variable_set(@cache_ivar, nil)
        @owner.instance_variable_set(@held_ivar, nil) if @held_ivar && @owner.instance_variable_defined?(@held_ivar)
        if (ac = ::Fiber[:__rh_assoc_cache]) && (sub = ac[@owner])
          sub.delete(@reader_name.to_sym)
        end
        @owner._rh_set_batch_peers(nil) if @owner.respond_to?(:_rh_set_batch_peers)
        nil
      end
    end
  end
end

# Rails' `ActiveModel::Type` namespace (e.g. `ActiveModel::Type::Boolean.new.cast`),
# mirroring `ActiveRecord::Type` on CRuby.
module ActiveModel
  module Type
    class Value
      def cast(value)
        value
      end
    end unless const_defined?(:Value)

    class Boolean < Value
      require "set"
      FALSE_VALUES = Set[false, 0, "0", :"0", "f", :f, "F", :F, "false", :false, "FALSE", :FALSE, "off", :off, "OFF", :OFF].freeze

      def cast(value)
        return nil if value.nil? || value == ""
        !FALSE_VALUES.include?(value)
      end
    end unless const_defined?(:Boolean)

    class Integer < Value
      def cast(value)
        return nil if value.nil? || value == ""
        value.to_i
      end
    end unless const_defined?(:Integer)

    class Float < Value
      def cast(value)
        return nil if value.nil? || value == ""
        value.to_f
      end
    end unless const_defined?(:Float)

    class String < Value
      def cast(value)
        return nil if value.nil?
        value.to_s
      end
    end unless const_defined?(:String)

    def self.lookup(name, **_kwargs)
      case name.to_sym
      when :boolean then Boolean.new
      when :integer then Integer.new
      when :float then Float.new
      when :string then String.new
      else Value.new
      end
    end unless respond_to?(:lookup)
  end
end

# Not inside ActiveModel, where `Relation` names nothing and the prepend never ran.
module ActiveRecord
  # Tag `sql.active_record` notifications with `"<Model> Load"` while a
  # relation hydrates model rows, matching Rails' ActiveRecord::LogSubscriber.
  if const_defined?(:Relation)
    module RelationSqlLoadName
      def load_records
        return super unless defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.sql_listening?
        scoped = true
        prev_name = Thread.current[:__rh_sql_query_name]
        prev_cols = Thread.current[:__rh_sql_wildcard_cols]
        prev_tbl = Thread.current[:__rh_sql_wildcard_table]
        if @model
          qname = @model.respond_to?(:_rh_load_name) ? @model._rh_load_name : (@model.respond_to?(:name) && @model.name ? "#{@model.name} Load" : nil)
          Thread.current[:__rh_sql_query_name] = qname if qname
          if @select_sql.nil? && @from.nil? && @model.respond_to?(:_columns_sql) &&
             !(@model.respond_to?(:ignored_columns) && !@model.ignored_columns.empty?)
            Thread.current[:__rh_sql_wildcard_cols] = @model._columns_sql
            Thread.current[:__rh_sql_wildcard_table] = @table
          end
        end
        super
      ensure
        if scoped
          Thread.current[:__rh_sql_query_name] = prev_name
          Thread.current[:__rh_sql_wildcard_cols] = prev_cols
          Thread.current[:__rh_sql_wildcard_table] = prev_tbl
        end
      end
    end
    Relation.prepend(RelationSqlLoadName)
  end
end

# Format `Time` binds in canonical UTC (`YYYY-MM-DD HH:MM:SS.ffffff`) and
# `Date` binds as ISO-8601 when quoting SQL literals for SQLite/Arel, so
# comparisons against stored UTC timestamp columns do not drift by local offset.
if defined?(Arel::Nodes) && Arel::Nodes.respond_to?(:quote_scalar)
  module ArelQuoteScalarTemporal
    def quote_scalar(value)
      if value.is_a?(Time)
        return Db.escape_string(ActiveSupport.format_db_time(value))
      elsif defined?(Date) && value.is_a?(Date)
        return Db.escape_string(value.iso8601)
      elsif defined?(BigDecimal) && value.is_a?(BigDecimal)
        return value.to_s("F")
      end
      super
    end
  end
  Arel::Nodes.singleton_class.prepend(ArelQuoteScalarTemporal)
end

# Honor `Thread.current[:__rh_sql_query_name]` in `sql.active_record` payloads
# across every publish path (`Notifications.sql`, `sql_publish`, and request
# timing hooks) without altering arity or duplicating timing logic.
# Also normalize compiled full-model projections (`SELECT "t"."id" AS id, ...
# FROM t`) to Rails' canonical `SELECT "t".* FROM "t"` in notification payloads
# so SQL assertions and log subscribers see the same shape Rails emits.
if defined?(ActiveSupport::Notifications)
  module ActiveSupportNotificationsSqlName
    NORM_IDENT_RE = /\A[a-z_][a-z0-9_]*\z/.freeze
    NORM_COUNT_RE = /\ASELECT COUNT\(\*\) AS n FROM "?([a-z_][a-z0-9_]*)"?(\s|\z)/.freeze
    NORM_WHERE_IN_RE = /("[a-z_][a-z0-9_]*"\."[a-z_][a-z0-9_]*"\s+IN\s*\()(\s*-?\d+(?:\s*,\s*-?\d+)*\s*)(\))/i.freeze
    NORM_WHERE_EQ_RE = /("[a-z_][a-z0-9_]*"\."[a-z_][a-z0-9_]*"\s*=\s*)-?\d+(?=\s|\)|;|\z)/i.freeze
    NORM_SQL_CACHE_CAP = 1024
    NORM_HEAD_CACHE_CAP = 256
    NORM_CACHE_MUTEX = Mutex.new
    NORM_SQL_CACHE = {}
    NORM_HEAD_CACHE = {}
    NORM_TBL_DOT_RES = {}
    NORM_COL_TAIL_RES = {}

    def _rh_table_has_ignored_columns?(tbl)
      defined?(ActiveRecord::Base) && ActiveRecord::Base.respond_to?(:_cruby_models_for_table) &&
        ActiveRecord::Base._cruby_models_for_table(tbl).any? { |m| m.respond_to?(:ignored_columns) && !m.ignored_columns.empty? }
    end

    def _rh_select_head_table(head)
      hit = NORM_CACHE_MUTEX.synchronize { NORM_HEAD_CACHE[head] }
      return hit == :none ? nil : hit unless hit.nil?
      tbl = nil
      if head.start_with?('SELECT "')
        q2 = head.byteindex('"."id" AS id, "', 8)
        if q2
          cand = head.byteslice(8, q2 - 8)
          if NORM_IDENT_RE.match?(cand)
            col_re = NORM_CACHE_MUTEX.synchronize do
              NORM_COL_TAIL_RES[cand] ||= /\A(?:, "#{Regexp.escape(cand)}"\."[a-z_][a-z0-9_]*" AS [a-z_][a-z0-9_]*)+\z/
            end
            tail_cols = head.byteslice(q2 + 12, head.bytesize - (q2 + 12))
            tbl = -cand if col_re.match?(tail_cols)
          end
        end
      end
      NORM_CACHE_MUTEX.synchronize do
        NORM_HEAD_CACHE.clear if NORM_HEAD_CACHE.size >= NORM_HEAD_CACHE_CAP
        NORM_HEAD_CACHE[-head] = tbl.nil? ? :none : tbl
      end
      tbl
    end

    def _rh_normalize_notification_sql(sql, cols = Thread.current[:__rh_sql_wildcard_cols], tbl = Thread.current[:__rh_sql_wildcard_table])
      return sql unless sql.is_a?(String)
      cacheable = sql.bytesize <= 24_576
      if cacheable
        cache_key = cols ? (tbl ? "#{cols}\0#{tbl}\0#{sql}" : sql) : sql
        cached = NORM_CACHE_MUTEX.synchronize { NORM_SQL_CACHE[cache_key] }
        if cached
          dep_tbl = cached[1]
          if dep_tbl.nil? || (_rh_table_has_ignored_columns?(dep_tbl) != cached[2])
            return cached[0]
          end
        end
      end
      out = sql
      dep_tbl = nil
      was_collapsed = false
      if cols && tbl
        prefix = "SELECT #{cols} FROM "
        if out.start_with?(prefix)
          rest = out.byteslice(prefix.bytesize, out.bytesize - prefix.bytesize)
          if rest
            tlen = tbl.bytesize
            if rest.start_with?(tbl) && (rest.bytesize == tlen || rest.getbyte(tlen) <= 32)
              rest = %("#{tbl}"#{rest.byteslice(tlen, rest.bytesize - tlen)})
            end
            out = %(SELECT "#{tbl}".* FROM #{rest})
          end
        end
      end
      # Adapter-emitted find_by_ids / preload SQL (`SELECT "t"."c" AS c, ... FROM t WHERE t.id ...`):
      # collapse full-table `"t"."col" AS col` projections and quote unquoted `FROM t` / `t.col`.
      if out.equal?(sql) && out.start_with?('SELECT "')
        from_idx = out.byteindex(" FROM ")
        if from_idx
          head = out.byteslice(0, from_idx)
          t = _rh_select_head_table(head)
          if t
            after_raw = out.byteslice(from_idx + 6, out.bytesize - (from_idx + 6))
            tlen = t.bytesize
            after_from = if after_raw.start_with?(t) && (after_raw.bytesize == tlen || ((b = after_raw.getbyte(tlen)) == 32 || (b >= 9 && b <= 13)))
              after_raw.byteslice(tlen, after_raw.bytesize - tlen)
            elsif after_raw.start_with?(%("#{t}")) && (after_raw.bytesize == tlen + 2 || ((b = after_raw.getbyte(tlen + 2)) == 32 || (b >= 9 && b <= 13)))
              after_raw.byteslice(tlen + 2, after_raw.bytesize - (tlen + 2))
            end
            if after_from
              dep_tbl = t
              unless _rh_table_has_ignored_columns?(t)
                dot_re = NORM_CACHE_MUTEX.synchronize do
                  NORM_TBL_DOT_RES[t] ||= /\b#{Regexp.escape(t)}\.([a-z_][a-z0-9_]*)\b/
                end
                after_from = after_from.gsub(dot_re, %("#{t}"."\\1")) if after_from.include?("#{t}.")
                out = %(SELECT "#{t}".* FROM "#{t}"#{after_from})
                was_collapsed = true
              end
            end
          end
        end
      end
      # Normalize compiled `SELECT COUNT(*) AS n FROM t` to Rails' `SELECT COUNT(*) FROM "t"`.
      if out.start_with?("SELECT COUNT(*) AS n FROM ") && out =~ NORM_COUNT_RE
        out = %(SELECT COUNT(*) FROM "#{$1}"#{$2}#{$'})
      end
      # Normalize inlined integer literals in quoted-column `WHERE` predicates
      # (`"t"."c" IN (1, 2)` -> `"t"."c" IN (?, ?)`, `"t"."c" = 1` -> `"t"."c" = ?`)
      # to match Rails' bound-parameter SQL shape in `sql.active_record` notifications.
      if (w_idx = out.byteindex(" WHERE "))
        tail = out.byteslice(w_idx + 7, out.bytesize - (w_idx + 7))
        if tail.include?('"."')
          norm_tail = tail
          if norm_tail.include?("(")
            norm_tail = norm_tail.gsub(NORM_WHERE_IN_RE) do
              prefix_in = $1
              nums = $2
              suffix_in = $3
              count = nums.count(",") + 1
              count == 1 ? "#{prefix_in}?#{suffix_in}" : "#{prefix_in}?#{", ?" * (count - 1)}#{suffix_in}"
            end
          end
          if norm_tail.include?("=")
            norm_tail = norm_tail.gsub(NORM_WHERE_EQ_RE, '\1?')
          end
          out = "#{out.byteslice(0, w_idx)} WHERE #{norm_tail}" unless norm_tail.equal?(tail) || norm_tail == tail
        end
      end
      if cacheable
        frozen_out = out.frozen? ? out : out.dup.freeze
        NORM_CACHE_MUTEX.synchronize do
          NORM_SQL_CACHE.clear if NORM_SQL_CACHE.size >= NORM_SQL_CACHE_CAP
          NORM_SQL_CACHE[cache_key] = [frozen_out, dep_tbl, was_collapsed].freeze
        end
        out = frozen_out
      end
      out
    end

    def publish(name, started, finished, payload)
      if name == "sql.active_record" && payload.is_a?(Hash)
        unless payload.is_a?(ActiveSupport::Notifications::LazySqlPayload) && payload.__rh_sql_normalized?
          new_name = if payload[:name].nil? || payload[:name] == "SQL"
            qn = Thread.current[:__rh_sql_query_name]
            qn && qn != "SQL" ? qn : nil
          end
          orig_sql = payload[:sql]
          norm_sql = orig_sql ? _rh_normalize_notification_sql(orig_sql) : nil
          need_conn = !payload.key?(:connection) && defined?(ActiveRecord::Base) && ActiveRecord::Base.respond_to?(:connection)
          if new_name || need_conn || (norm_sql && !norm_sql.equal?(orig_sql))
            if !payload.is_a?(ActiveSupport::Notifications::LazySqlPayload) && !payload.key?(:binds)
              was_frozen = payload.frozen?
              lazy = ActiveSupport::Notifications::LazySqlPayload.from_hash(was_frozen ? payload.dup : payload, orig_sql)
              lazy[:name] = new_name if new_name
              lazy[:sql] = norm_sql if norm_sql && !norm_sql.equal?(orig_sql)
              lazy[:connection] = ActiveRecord::Base.connection if need_conn
              lazy.__rh_mark_sql_normalized!
              lazy.freeze if was_frozen
              payload = lazy
            else
              was_frozen = payload.frozen?
              payload = payload.dup
              payload[:name] = new_name if new_name
              payload[:sql] = norm_sql if norm_sql && !norm_sql.equal?(orig_sql)
              payload[:connection] = ActiveRecord::Base.connection if need_conn
              payload.__rh_mark_sql_normalized! if payload.is_a?(ActiveSupport::Notifications::LazySqlPayload)
              payload.freeze if was_frozen
            end
          end
        end
      end
      super(name, started, finished, payload)
    end
  end
  ActiveSupport::Notifications.singleton_class.prepend(ActiveSupportNotificationsSqlName)
end

if defined?(ActiveRecord::TransactionHooks) && defined?(ActiveSupport::Notifications)
  module ActiveRecordTransactionNotificationsCruby
    def began
      super
      Fiber[:__rh_txn_started_at] = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    end

    def committed
      started = Fiber[:__rh_txn_started_at]
      Fiber[:__rh_txn_started_at] = nil
      super
      if started
        finished = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        ActiveSupport::Notifications.publish(
          "transaction.active_record",
          started,
          finished,
          { connection: ActiveRecord::Base.connection, outcome: :commit }
        )
      end
    end

    def rolled_back
      started = Fiber[:__rh_txn_started_at]
      Fiber[:__rh_txn_started_at] = nil
      super
      if started
        finished = Process.clock_gettime(Process::CLOCK_MONOTONIC)
        ActiveSupport::Notifications.publish(
          "transaction.active_record",
          started,
          finished,
          { connection: ActiveRecord::Base.connection, outcome: :rollback }
        )
      end
    end
  end
  ActiveRecord::TransactionHooks.singleton_class.prepend(ActiveRecordTransactionNotificationsCruby)
end

# Preserve the receiver's explicit `TimeZone` (set by `in_time_zone` /
# `TimeZone#local`) or fixed UTC offset across calendar arithmetic and
# day/month/year boundary helpers, matching Rails' `TimeWithZone`. Loaded here
# (after `active_support_ext.rb` and `active_support_calendar.rb`).
if defined?(ActiveSupport)
  # Cache parsed TZif `TimeZoneData` objects on CRuby so repeated `in_time_zone`
  # calls do not re-open and re-parse `/usr/share/zoneinfo/...` on every timestamp.
  # Keyed by `[tzdir, iana]` so tests overriding `ENV["TZDIR"]` stay isolated, and
  # only valid `TimeZoneData` instances are cached (invalid names still raise).
  if ActiveSupport.const_defined?(:TimeZoneData)
    module ActiveSupportTimeZoneDataFrozenName
      def initialize(name, *rest)
        super(name.is_a?(String) && !name.frozen? ? -name.dup : name, *rest)
      end
    end
    ActiveSupport::TimeZoneData.prepend(ActiveSupportTimeZoneDataFrozenName)
  end

  if ActiveSupport.respond_to?(:find_zone!)
    module ActiveSupportFindZoneCache
      ZONE_CACHE = {}
      ZONE_CACHE_MUTEX = Mutex.new

      def find_zone!(zone)
        raw = zone.to_s
        iana = ActiveSupport::ZONE_NAMES[raw] || raw
        dir = ENV["TZDIR"] || "/usr/share/zoneinfo"
        key = "#{dir}\0#{iana}"
        hit = ZONE_CACHE_MUTEX.synchronize { ZONE_CACHE[key] }
        return hit unless hit.nil?
        data = super(raw.frozen? ? raw : -raw.dup)
        ZONE_CACHE_MUTEX.synchronize { ZONE_CACHE[key] ||= data }
      end
    end
    ActiveSupport.singleton_class.prepend(ActiveSupportFindZoneCache)
  end

  module ActiveSupport
    # Store non-UTC explicit zones for Time objects in a WeakMap instead of
    # attaching ivars to `Time` instances (which allocates a `FL_EXIVAR` global
    # side-table slot on every hydrated timestamp).
    RH_TIME_ZONES = ObjectSpace::WeakMap.new
    RH_TIME_ZONE_NAMES = {}
    RH_TIME_ZONE_NAMES_MUTEX = Mutex.new
    RH_NO_CANON_UTC = Object.new.freeze
    RH_THREAD_TZ_MUTEX = Mutex.new
    @__rh_thread_tz_depth = 0
    @__rh_utc_alias_tz_count = 0
    @__rh_canon_utc_zone = (
      (dz = DEFAULT_ZONE[0]) && dz.respond_to?(:name) && dz.name == "UTC"
    ) ? dz : RH_NO_CANON_UTC

    def self._rh_canonical_utc_now?
      @__rh_thread_tz_depth == 0 && DEFAULT_ZONE[0].equal?(@__rh_canon_utc_zone)
    end

    def self._rh_tag_time_zone(t, zname, is_utc = nil)
      RH_TIME_ZONES[t] = zname
      name_str = zname.is_a?(String) ? zname : zname.name
      if name_str != "UTC" && (is_utc.nil? ? ActiveSupport::JSON.utc_zone_name?(name_str) : is_utc)
        @__rh_utc_alias_tz_count += 1
      end
      zname
    end

    def self.retain_time_zone_name(name)
      s = name.to_s
      RH_TIME_ZONE_NAMES[s] || RH_TIME_ZONE_NAMES_MUTEX.synchronize { RH_TIME_ZONE_NAMES[s] ||= -s }
    end

    def self._rh_note_thread_tz_change(old_zone, new_zone)
      if old_zone.nil? && !new_zone.nil?
        RH_THREAD_TZ_MUTEX.synchronize { @__rh_thread_tz_depth += 1 }
      elsif !old_zone.nil? && new_zone.nil?
        RH_THREAD_TZ_MUTEX.synchronize { @__rh_thread_tz_depth -= 1 if @__rh_thread_tz_depth > 0 }
      end
      nil
    end

    class << self
      alias_method :_rh_shared_set_default_zone, :set_default_zone unless method_defined?(:_rh_shared_set_default_zone)
      alias_method :_rh_shared_use_zone, :use_zone unless method_defined?(:_rh_shared_use_zone)
    end

    def self.set_default_zone(name)
      _rh_shared_set_default_zone(name)
      @__rh_canon_utc_zone = DEFAULT_ZONE[0] if name.to_s == "UTC" && !DEFAULT_ZONE[0].nil?
      nil
    end

    def self.use_zone(zone)
      previous = Thread.current[:rh_time_zone]
      previous_label = Thread.current[:rh_time_zone_label]
      new_zone = zone.nil? ? nil : find_zone!(zone)
      _rh_note_thread_tz_change(previous, new_zone)
      Thread.current[:rh_time_zone] = new_zone
      Thread.current[:rh_time_zone_label] = zone.nil? ? nil : zone.to_s
      begin
        yield
      ensure
        cur = Thread.current[:rh_time_zone]
        _rh_note_thread_tz_change(cur, previous)
        Thread.current[:rh_time_zone] = previous
        Thread.current[:rh_time_zone_label] = previous_label
      end
    end

    def self.local_time_in_zone(zone, y, mo, d, h, mi, s, nsec)
      guess = Time.utc(y, mo, d, h, mi, s).to_i
      epoch = guess - zone.offset_at(guess - zone.offset_at(guess))
      if epoch + zone.offset_at(epoch) != guess
        later = guess
        tries = 0
        while epoch + zone.offset_at(epoch) != later && tries < 24
          later += 3600
          epoch = later - zone.offset_at(later - zone.offset_at(later))
          tries += 1
        end
      else
        [3600, 1800].each do |step|
          earlier = epoch - step
          if earlier + zone.offset_at(earlier) == guess
            epoch = earlier
            break
          end
        end
      end
      present_in_zone(Time.at(epoch, nsec, :nsec), zone)
    end

    class TimeZoneData
      def _rh_zname
        @_rh_zname ||= ActiveSupport.retain_time_zone_name(@name)
      end

      def _rh_is_utc?
        @_rh_is_utc = ActiveSupport::JSON.utc_zone_name?(@name) if @_rh_is_utc.nil?
        @_rh_is_utc
      end

      def _rh_canonical_utc?
        @_rh_canon_utc = (@name == "UTC") if @_rh_canon_utc.nil?
        @_rh_canon_utc
      end

      def _rh_offset_at(epoch)
        if @rule.empty?
          return @initial_offset if @transitions.empty?
          return @offsets[-1] if epoch >= @transitions[-1]
        end
        offset_at(epoch)
      end
    end

    def self.time_zone_name_match?(existing, zname)
      return false if existing.nil?
      return true if existing.equal?(zname)
      existing.is_a?(String) ? existing == zname : existing.name == zname
    end
    private_class_method :time_zone_name_match?

    def self.present_in_zone(t, zone)
      zname = zone.respond_to?(:_rh_zname) ? zone._rh_zname : retain_time_zone_name(zone.name)
      is_utc = zone.respond_to?(:_rh_is_utc?) ? zone._rh_is_utc? : ActiveSupport::JSON.utc_zone_name?(zname)
      if is_utc
        if zname == "UTC"
          return t.getutc if t.utc? && t.frozen?
          return t if t.utc? && !t.frozen? && @__rh_utc_alias_tz_count == 0
          existing = (!t.utc? || @__rh_utc_alias_tz_count > 0) ? RH_TIME_ZONES[t] : nil
          return t if t.utc? && !t.frozen? && existing.nil?
          res = t.getutc
          RH_TIME_ZONES.delete(res) unless existing.nil?
          return res
        else
          existing = (!t.utc? || @__rh_utc_alias_tz_count > 0) ? RH_TIME_ZONES[t] : nil
          return t if t.utc? && !t.frozen? && time_zone_name_match?(existing, zname)
          res = t.getutc
          _rh_tag_time_zone(res, zname, true)
          return res
        end
      end
      off = zone.respond_to?(:_rh_offset_at) ? zone._rh_offset_at(t.to_i) : zone.offset_at(t.to_i)
      existing = (!t.utc? || @__rh_utc_alias_tz_count > 0) ? RH_TIME_ZONES[t] : nil
      if time_zone_name_match?(existing, zname) && t.utc_offset == off
        return t unless t.frozen?
        res = t.dup
        RH_TIME_ZONES[res] = zname
        return res
      end
      res = t.getlocal(off)
      RH_TIME_ZONES[res] = zname
      res
    end

    def self.present_db(t)
      return nil if t.nil?
      if @__rh_thread_tz_depth == 0 && DEFAULT_ZONE[0].equal?(@__rh_canon_utc_zone) && t.utc?
        return t.getutc if t.frozen?
        return t if @__rh_utc_alias_tz_count == 0 || RH_TIME_ZONES[t].nil?
      end
      zone = Thread.current[:rh_time_zone] || DEFAULT_ZONE[0]
      return t.getlocal if zone.nil?
      if zone.respond_to?(:_rh_canonical_utc?) && zone._rh_canonical_utc? && t.utc?
        return t.getutc if t.frozen?
        return t if @__rh_utc_alias_tz_count == 0 || RH_TIME_ZONES[t].nil?
      end
      present_in_zone(t, zone)
    end

    def self.present(t)
      if @__rh_thread_tz_depth == 0 && DEFAULT_ZONE[0].equal?(@__rh_canon_utc_zone) && t.utc?
        return t.getutc if t.frozen?
        return t if @__rh_utc_alias_tz_count == 0 || RH_TIME_ZONES[t].nil?
      end
      zone = Thread.current[:rh_time_zone] || DEFAULT_ZONE[0]
      return t.getlocal if zone.nil?
      if zone.respond_to?(:_rh_canonical_utc?) && zone._rh_canonical_utc? && t.utc?
        return t.getutc if t.frozen?
        return t if @__rh_utc_alias_tz_count == 0 || RH_TIME_ZONES[t].nil?
      end
      present_in_zone(t, zone)
    end

    def self.in_time_zone(t, zone)
      req_name = if zone.nil?
        nil
      elsif zone.respond_to?(:offset_at)
        zone.name
      else
        zone.respond_to?(:name) ? zone.name : zone.to_s
      end
      resolved = if zone.nil?
        current_zone
      elsif zone.respond_to?(:offset_at)
        zone
      else
        find_zone!(req_name)
      end
      if t.is_a?(Date) && !t.is_a?(Time)
        return resolved ? local_time_in_zone(resolved, t.year, t.month, t.day, 0, 0, 0, 0) : Time.local(t.year, t.month, t.day, 0, 0, 0)
      end
      return t.getlocal if resolved.nil?
      if req_name == "UTC" && ActiveSupport::JSON.utc_zone_name?(resolved.name)
        return t if t.utc? && !t.frozen? && @__rh_utc_alias_tz_count == 0
        existing = (!t.utc? || @__rh_utc_alias_tz_count > 0) ? RH_TIME_ZONES[t] : nil
        return t if t.utc? && !t.frozen? && existing.nil?
        res = t.getutc
        RH_TIME_ZONES.delete(res) unless existing.nil?
        return res
      end
      present_in_zone(t, resolved)
    end

    def self.resolve_stored_zone(zone)
      return nil if zone.nil?
      return zone unless zone.is_a?(String)
      cz = current_zone
      return cz if !cz.nil? && cz.name == zone
      dz = DEFAULT_ZONE[0]
      return dz if !dz.nil? && dz.name == zone
      iana = ZONE_NAMES[zone] || zone
      if iana == "UTC" || iana == "Etc/UTC" || iana == "Etc/UCT" || iana == "GMT" || iana == "Etc/GMT" ||
         ActiveSupport::JSON.utc_zone_name?(zone)
        return TimeZoneData.new(zone, [], [], 0, [], [], [], "UTC", [])
      end
      find_zone!(zone)
    end

    def self.stored_zone_for_time(t)
      return nil if t.utc? && @__rh_utc_alias_tz_count == 0
      z = RH_TIME_ZONES[t]
      return nil if z.nil?
      if t.utc?
        zname = z.is_a?(String) ? z : z.name
        return nil unless ActiveSupport::JSON.utc_zone_name?(zname)
      end
      resolve_stored_zone(z)
    end
    private_class_method :stored_zone_for_time

    # The zone `in_time_zone("Tokyo")` moved it to, which this tree keeps beside the Time.
    def self.zone_of(t)
      stored_zone_for_time(t) || current_zone
    end

    def self.time_in_zone_of(t, y, mo, d, h, mi, s, nsec)
      zone = stored_zone_for_time(t)
      return local_time_in_zone(zone, y, mo, d, h, mi, s, nsec) unless zone.nil?
      if t.utc?
        return Time.at(Time.utc(y, mo, d, h, mi, s).to_i, nsec, :nsec).getutc
      end
      cz = current_zone
      if !cz.nil? && cz.offset_at(t.to_i) == t.utc_offset
        return local_time_in_zone(cz, y, mo, d, h, mi, s, nsec)
      end
      Time.at(Time.utc(y, mo, d, h, mi, s).to_i - t.utc_offset, nsec, :nsec).getlocal(t.utc_offset)
    end

    def self.civil_time(t, y, mo, d, h, mi, s, nsec)
      time_in_zone_of(t, y, mo, d, h, mi, s, nsec)
    end

    def self.elapsed(t, seconds)
      return t if seconds == 0
      moved = t + seconds
      zone = stored_zone_for_time(t)
      return present_in_zone(moved, zone) unless zone.nil?
      zone = current_zone
      return moved if t.utc? || zone.nil? || zone.offset_at(t.to_i) != t.utc_offset
      present_in_zone(moved, zone)
    end

    def self.days_since(t, n = 1)
      d = Date.new(t.year, t.month, t.day) + n
      time_in_zone_of(t, d.year, d.month, d.day, t.hour, t.min, t.sec, t.nsec)
    end

    def self.months_since(t, n = 1)
      total = t.year * 12 + t.month - 1 + n
      y = total / 12
      m = total % 12 + 1
      last = days_in_month(y, m)
      time_in_zone_of(t, y, m, t.day > last ? last : t.day, t.hour, t.min, t.sec, t.nsec)
    end

    def self.beginning_of_minute(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, t.min, 0, 0)
    end

    def self.end_of_minute(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, t.min, 59, 999_999_999)
    end

    def self.beginning_of_hour(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, 0, 0, 0)
    end

    def self.end_of_hour(t)
      time_in_zone_of(t, t.year, t.month, t.day, t.hour, 59, 59, 999_999_999)
    end

    def self.beginning_of_day(t)
      time_in_zone_of(t, t.year, t.month, t.day, 0, 0, 0, 0)
    end

    def self.end_of_day(t)
      time_in_zone_of(t, t.year, t.month, t.day, 23, 59, 59, 999_999_999)
    end

    def self.noon(t)
      time_in_zone_of(t, t.year, t.month, t.day, 12, 0, 0, 0)
    end

    def self.beginning_of_week(t, start = 1)
      d = Date.new(t.year, t.month, t.day) - ((t.wday + 7 - start) % 7)
      time_in_zone_of(t, d.year, d.month, d.day, 0, 0, 0, 0)
    end

    def self.end_of_week(t, start = 1)
      end_of_day(days_since(beginning_of_week(t, start), 6))
    end

    def self.beginning_of_month(t)
      time_in_zone_of(t, t.year, t.month, 1, 0, 0, 0, 0)
    end

    def self.end_of_month(t)
      time_in_zone_of(t, t.year, t.month, days_in_month(t.year, t.month), 23, 59, 59, 999_999_999)
    end

    def self.beginning_of_year(t)
      time_in_zone_of(t, t.year, 1, 1, 0, 0, 0, 0)
    end

    def self.end_of_year(t)
      time_in_zone_of(t, t.year, 12, 31, 23, 59, 59, 999_999_999)
    end

    def self.change_time(time, year, month, day, hour, min, sec, usec, nsec)
      new_year = year.nil? ? time.year : year
      new_month = month.nil? ? time.month : month
      new_day = day.nil? ? time.day : day
      new_hour = hour.nil? ? time.hour : hour
      new_min = min.nil? ? (hour.nil? ? time.min : 0) : min
      new_sec = sec.nil? ? (hour.nil? && min.nil? ? time.sec : 0) : sec
      raise ArgumentError, "Can't change both :nsec and :usec at the same time" unless nsec.nil? || usec.nil?
      new_nsec = time.nsec
      new_nsec = 0 unless hour.nil? && min.nil? && sec.nil?
      new_nsec = usec * 1000 unless usec.nil?
      new_nsec = nsec unless nsec.nil?
      raise ArgumentError, "argument out of range" if new_nsec < 0 || new_nsec >= 1_000_000_000
      time_in_zone_of(time, new_year, new_month, new_day, new_hour, new_min, new_sec, new_nsec)
    end
  end

  if ActiveSupport.const_defined?(:TimeZone)
    class ActiveSupport::TimeZone
      def self.[](arg)
        lookup(arg)
      end unless respond_to?(:[])

      def local(*args)
        t = Time.utc(*args)
        ActiveSupport.local_time_in_zone(@data, t.year, t.month, t.day, t.hour, t.min, t.sec, t.nsec)
      end unless method_defined?(:local)

      def at(*args)
        ActiveSupport.present_in_zone(Time.at(*args), @data)
      end unless method_defined?(:at)
    end

    module ActiveSupportTimeZoneLocalTag
      def local(*args)
        res = super
        zname = instance_variable_defined?(:@name) ? instance_variable_get(:@name) : nil
        if res.is_a?(Time) && zname && zname != "UTC"
          ActiveSupport._rh_tag_time_zone(res, ActiveSupport.retain_time_zone_name(zname))
        end
        res
      end
    end
    ActiveSupport::TimeZone.prepend(ActiveSupportTimeZoneLocalTag)
  end

  # CRuby NFC normalization before shared `ActiveSupport::Inflector.transliterate`
  # so decomposed Latin sequences like `"e\u0301"` transliterate as `"e"`, matching
  # Rails 8.1 / I18n, without depending on `unicode_normalize` in strict targets.
  # Loaded here (after `active_support_ext.rb` defines `ActiveSupport::Inflector`).
  if ActiveSupport.const_defined?(:Inflector) && ActiveSupport::Inflector.respond_to?(:transliterate)
    module ActiveSupport::Inflector
      class << self
        alias_method :rh_shared_transliterate, :transliterate unless method_defined?(:rh_shared_transliterate)

        def transliterate(string, replacement = "?")
          s = string.to_s
          if s.valid_encoding?
            if s.encoding == Encoding::UTF_8
              s = s.unicode_normalize(:nfc)
            elsif s.encoding.ascii_compatible?
              begin
                s = s.encode(Encoding::UTF_8).unicode_normalize(:nfc)
              rescue Encoding::UndefinedConversionError, Encoding::InvalidByteSequenceError
              end
            end
          end
          rh_shared_transliterate(s, replacement)
        end
      end
    end
  end
end

# Rails' `Date#in_time_zone(zone = Time.zone)`: midnight of this civil date
# in the requested zone (or current zone when omitted; nil returns self).
class Date
  unless method_defined?(:in_time_zone)
    def in_time_zone(zone = :__rh_current_zone)
      return self if zone.nil?
      zone_arg = zone == :__rh_current_zone ? nil : zone
      ActiveSupport.in_time_zone(self, zone_arg)
    end
  end
end

# Pathname-compatible file/path helpers on `Rails::AppPath` (`Rails.root` /
# `Rails.root.join(...)`) on CRuby.
if defined?(Rails::AppPath)
  require "pathname"
  module Rails
    class AppPath
      def to_pathname
        Pathname.new(@base)
      end

      def file?
        File.file?(@base)
      end

      def directory?
        File.directory?(@base)
      end

      def executable?
        File.executable?(@base)
      end

      def readable?
        File.readable?(@base)
      end

      def symlink?
        File.symlink?(@base)
      end

      def size
        File.size(@base)
      end

      def read(*args, **kwargs)
        File.read(@base, *args, **kwargs)
      end

      def binread(*args)
        File.binread(@base, *args)
      end

      def mtime
        File.mtime(@base)
      end

      def extname
        File.extname(@base)
      end

      def basename(*args)
        Pathname.new(File.basename(@base, *args))
      end

      def dirname
        AppPath.new(File.dirname(@base))
      end

      def cleanpath
        AppPath.new(to_pathname.cleanpath.to_s)
      end

      def realpath
        AppPath.new(File.realpath(@base))
      end

      def children(with_directory = true)
        to_pathname.children(with_directory)
      end

      def relative_path_from(base_directory)
        to_pathname.relative_path_from(Pathname.new(base_directory.to_s))
      end
    end
  end
end

# Distinguish post-COMMIT SQL notification failures from SQLite COMMIT
# failures: once COMMIT succeeds, run commit bookkeeping before raising any
# SQL subscriber exception.
module ActiveRecord
  module TransactionCommitNotification
    def transaction(*args, **kwargs, &block)
      already = Fiber[:rh_capture_commit_notify_error]
      return super if already
      Fiber[:rh_capture_commit_notify_error] = true
      Fiber[:rh_commit_notify_error] = nil
      begin
        result = super
        err = Fiber[:rh_commit_notify_error]
        Fiber[:rh_commit_notify_error] = nil
        raise err if err
        result
      ensure
        Fiber[:rh_capture_commit_notify_error] = false
        Fiber[:rh_commit_notify_error] = nil
      end
    end
  end

  Base.singleton_class.prepend(TransactionCommitNotification) unless Base.singleton_class.ancestors.include?(TransactionCommitNotification)
end

# CRuby query-cache helpers on `ActiveRecord::Base.connection`, delegating to
# the per-request query cache in `Db` / `ActiveRecord::Base.uncached`, plus
# `select_one`.
module ActiveRecord
  module DirtyCreateDefaultsBaseline
    def __track_saved_changes(was_new)
      if was_new && _dirty_baseline.nil?
        defaults = self.class._rh_column_defaults
        @__last_saved_attributes = defaults unless defaults.empty?
      end
      super
    end
  end
  Base.prepend(DirtyCreateDefaultsBaseline)

  # CRuby `instantiation.active_record` instrumentation for generated model
  # hydration paths (`_hydrate_all` and direct `from_stmt` readers). Zero
  # allocation when no listener is subscribed to `"instantiation.active_record"`.
  module HydrateAllInstrumentation
    def _hydrate_all(sql)
      sql_listen = defined?(ActiveSupport::Notifications) && ActiveSupport::Notifications.sql_listening?
      if sql_listen
        prev_qname = Thread.current[:__rh_sql_query_name]
        Thread.current[:__rh_sql_query_name] = _rh_load_name
      end
      listening = defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.instantiation_listening?
      if listening
        start = ActiveSupport::Notifications.monotonic_now
        prev = Thread.current[:__rh_instantiation_batched]
        Thread.current[:__rh_instantiation_batched] = true
      end
      begin
        results = super
      ensure
        Thread.current[:__rh_instantiation_batched] = prev if listening
        Thread.current[:__rh_sql_query_name] = prev_qname if sql_listen
      end
      if listening && results.is_a?(Array) && !results.empty?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: results.length, class_name: name }
        )
      end
      results
    end
  end

  module FromStmtInstrumentation
    def from_stmt(stmt)
      listening = defined?(ActiveSupport::Notifications) &&
                  ActiveSupport::Notifications.instantiation_listening? &&
                  !Thread.current[:__rh_instantiation_batched]
      start = listening ? ActiveSupport::Notifications.monotonic_now : nil
      rec = super
      if listening && !rec.nil?
        ActiveSupport::Notifications.publish(
          "instantiation.active_record",
          start,
          ActiveSupport::Notifications.monotonic_now,
          { record_count: 1, class_name: name }
        )
      end
      rec
    end
  end

  class Base
    # Not the value itself: Rails negates `live?`, which the app may define.
    def toggle(attribute)
      name = self.class._resolve_attribute_alias(attribute.to_s)
      # Not there when no source names it: an unnamed `open?` is left out of the output, and asks what its column holds.
      held = if respond_to?("#{name}?")
        public_send("#{name}?")
      else
        # Not the column where the app has a reader of its own: the query method asks the reader.
        value = respond_to?(name) ? public_send(name) : self[name.to_sym]
        value.is_a?(Numeric) ? !value.zero? : !ActiveSupport.blank?(value)
      end
      self[name.to_sym] = !held
      self
    end

    # Not `_assign_mass_attribute`, which knows the names the model itself declares: a parent class, a module or a gem may give a writer too.
    def _assign_unlisted_attribute(name, value)
      setter = "#{name}="
      respond_to?(setter) ? public_send(setter, value) : _unknown_mass_attribute(name.to_s)
      nil
    end

    EMPTY_MODELS = [].freeze
    @cruby_subclasses = []
    @__rh_models_by_table = nil
    @__rh_models_by_table_mutex = Mutex.new
    @__rh_prepend_epoch = 0
    @__rh_assoc_slots_epoch = 0

    class << self
      def _rh_load_name
        n = name
        return nil if n.nil?
        @_rh_load_name ||= "#{n} Load".freeze
      end

      def _rh_assoc_slots_epoch
        ActiveRecord::Base.instance_variable_get(:@__rh_assoc_slots_epoch)
      end

      def _rh_prepend_epoch
        ActiveRecord::Base.instance_variable_get(:@__rh_prepend_epoch)
      end

      def _rh_bump_direct_hydration_epoch!
        ActiveRecord::Base.instance_variable_set(:@__rh_prepend_epoch, _rh_prepend_epoch + 1)
      end

      def _rh_bump_assoc_slots_epoch!
        ActiveRecord::Base.instance_variable_set(:@__rh_assoc_slots_epoch, _rh_assoc_slots_epoch + 1)
      end

      def _rh_bump_prepend_epoch!
        _rh_bump_direct_hydration_epoch!
        _rh_bump_assoc_slots_epoch!
      end

      def method_added(method_name)
        _rh_bump_prepend_epoch!
        super
      end

      def method_removed(method_name)
        _rh_bump_prepend_epoch!
        super
      end

      def method_undefined(method_name)
        _rh_bump_prepend_epoch!
        super
      end

      def singleton_method_removed(method_name)
        _rh_bump_direct_hydration_epoch!
        super
      end

      def singleton_method_undefined(method_name)
        _rh_bump_direct_hydration_epoch!
        super
      end

      def _rh_record_direct_hydration_baseline
        @__rh_dh_baseline_recorded = true
        @__rh_dh_synth_init = instance_method(:initialize)
        @__rh_dh_synth_after_init = (instance_method(:after_initialize) rescue nil)
        @__rh_dh_synth_attrs = instance_method(:attributes) if method_defined?(:attributes)
        @__rh_dh_synth_snap = instance_method(:_attributes_snapshot) if method_defined?(:_attributes_snapshot)
        @__rh_dh_synth_instantiate = method(:instantiate).unbind if respond_to?(:instantiate)
        @__rh_dh_synth_writers = if respond_to?(:_rh_direct_hydration_writers)
          _rh_direct_hydration_writers.map do |w|
            m = (instance_method(w) rescue nil)
            [w, (m && m.owner.equal?(self)) ? m : nil].freeze
          end.freeze
        else
          [].freeze
        end
        _rh_bump_direct_hydration_epoch!
        nil
      end

      def _rh_direct_hydration_blocked?
        epoch = ActiveRecord::Base._rh_prepend_epoch
        return @__rh_direct_blocked if @__rh_direct_epoch == epoch
        blocked = _rh_compute_direct_hydration_blocked?
        @__rh_direct_blocked = blocked
        @__rh_direct_epoch = epoch
        blocked
      end

      def _rh_compute_direct_hydration_blocked?
        if respond_to?(:_rh_direct_hydration_owner) && !_rh_direct_hydration_owner.equal?(self)
          return true
        end
        # Allow ActiveRecord::RuntimeCallbacks' own prepended module as long as
        # it does not intercept `initialize` (i.e. only save/commit/validation
        # runtime callbacks were added, not `after_initialize`).
        rc_mod = instance_variable_defined?(:@__runtime_callbacks_module) ? @__runtime_callbacks_module : nil
        ancestors.each do |anc|
          break if anc.equal?(self)
          return true unless rc_mod && anc.equal?(rc_mod) && !rc_mod.method_defined?(:initialize, false)
        end
        if respond_to?(:__resolved_runtime_callbacks_for) && !__resolved_runtime_callbacks_for(:after_initialize).empty?
          return true
        end
        new_owner = (method(:new).owner rescue nil)
        return true unless new_owner == Class || new_owner == ActiveRecord::Base.singleton_class
        if respond_to?(:_rh_direct_hydration_writers) && !@__rh_dh_baseline_recorded
          return true
        end
        if @__rh_dh_baseline_recorded
          return true unless (instance_method(:initialize) rescue nil) == @__rh_dh_synth_init
          return true if @__rh_dh_synth_after_init && (instance_method(:after_initialize) rescue nil) != @__rh_dh_synth_after_init
          return true if @__rh_dh_synth_attrs && (instance_method(:attributes) rescue nil) != @__rh_dh_synth_attrs
          return true if @__rh_dh_synth_snap && (instance_method(:_attributes_snapshot) rescue nil) != @__rh_dh_synth_snap
          return true if @__rh_dh_synth_instantiate && (method(:instantiate).unbind rescue nil) != @__rh_dh_synth_instantiate
          return true unless (instance_method(:mark_persisted!).owner rescue nil) == ActiveRecord::Base
          return true unless (instance_method(:_note_hydrated).owner rescue nil) == ActiveRecord::Base
          @__rh_dh_synth_writers.each do |pair|
            return true if pair[1].nil?
            m = (instance_method(pair[0]) rescue nil)
            return true unless m == pair[1] && m.owner.equal?(self)
          end
        end
        false
      end
      private :_rh_compute_direct_hydration_blocked?

      def _cruby_subclasses
        ActiveRecord::Base.instance_variable_get(:@cruby_subclasses)
      end

      def _cruby_invalidate_table_cache!
        ActiveRecord::Base.instance_variable_get(:@__rh_models_by_table_mutex).synchronize do
          ActiveRecord::Base.instance_variable_set(:@__rh_models_by_table, nil)
        end
        nil
      end

      def _cruby_models_for_table(table)
        t = table.to_s
        mutex = ActiveRecord::Base.instance_variable_get(:@__rh_models_by_table_mutex)
        by_table = mutex.synchronize do
          map = ActiveRecord::Base.instance_variable_get(:@__rh_models_by_table)
          if map.nil?
            map = {}
            _cruby_subclasses.each do |klass|
              next unless klass.respond_to?(:table_name)
              begin
                kt = klass.table_name.to_s
                (map[kt] ||= []) << klass unless kt.empty?
              rescue NotImplementedError
                nil
              end
            end
            map.each_value(&:freeze)
            ActiveRecord::Base.instance_variable_set(:@__rh_models_by_table, map)
          end
          map
        end
        by_table[t] || EMPTY_MODELS
      end

      def inherited(subclass)
        super
        subs = ActiveRecord::Base.instance_variable_get(:@cruby_subclasses)
        subs << subclass unless subs.include?(subclass)
        _cruby_invalidate_table_cache!
      end

      def singleton_method_added(method_name)
        _rh_bump_direct_hydration_epoch!
        super
        if method_name == :_hydrate_all && !@_cruby_hydrate_all_hooked
          @_cruby_hydrate_all_hooked = true
          singleton_class.prepend(ActiveRecord::HydrateAllInstrumentation)
        elsif method_name == :from_stmt && !@_cruby_from_stmt_hooked
          @_cruby_from_stmt_hooked = true
          singleton_class.prepend(ActiveRecord::FromStmtInstrumentation)
        elsif method_name == :table_name
          _cruby_invalidate_table_cache!
        end
      end
    end
  end

  # Hook Module#append_features / #prepend_features / #extend_object instead of
  # overriding ActiveRecord::Base.include / .prepend / .extend directly so
  # Module-level observers (such as RoundhouseShapeObserver::Recorder) still
  # observe the real caller frame on `include` and `extend`.
  module DirectHydrationMixinHook
    def append_features(base)
      ActiveRecord::Base._rh_bump_prepend_epoch!
      super
    end

    def prepend_features(base)
      ActiveRecord::Base._rh_bump_prepend_epoch!
      super
    end

    def extend_object(obj)
      if obj.is_a?(Module)
        ActiveRecord::Base._rh_bump_direct_hydration_epoch!
      elsif obj.is_a?(ActiveRecord::Base) && !obj.frozen?
        obj.instance_variable_set(:@__rh_has_singleton_override, true)
      end
      super
    end

    def method_added(method_name)
      ActiveRecord::Base._rh_bump_prepend_epoch!
      super
    end

    def method_removed(method_name)
      ActiveRecord::Base._rh_bump_prepend_epoch!
      super
    end

    def method_undefined(method_name)
      ActiveRecord::Base._rh_bump_prepend_epoch!
      super
    end
  end
  ::Module.prepend(DirectHydrationMixinHook) unless ::Module.ancestors.include?(DirectHydrationMixinHook)

  class Connection
    # Rails' `DatabaseStatements#select_rows(sql, name = nil, binds = [])`:
    # return positional value Arrays in SQL projection order directly from the
    # prepared statement rather than via `Hash#values`, so queries selecting two
    # identically-named columns from joined tables (e.g. `a.wip, b.wip, c.count`)
    # keep every projected column instead of collapsing colliding Hash keys.
    def select_rows(sql, _name = nil, binds = [])
      query_sql = if binds.nil? || (binds.respond_to?(:empty?) && binds.empty?)
        sql.to_s
      else
        values = binds.map do |bind|
          if bind.respond_to?(:value_for_database)
            bind.value_for_database
          elsif bind.respond_to?(:value)
            bind.value
          else
            bind
          end
        end
        ActiveRecord::Base.sanitize_sql([sql.to_s] + values)
      end
      Db.enter_slot(@slot, @base) if @slot != -1
      begin
        stmt = if defined?(SqliteAdapter::DML_QUERY) && query_sql.match?(SqliteAdapter::DML_QUERY)
          Db.exec_returning(ActiveRecord::Relation.inline_sql(query_sql))
        else
          Db.prepare(query_sql)
        end
        rows = []
        begin
          ncols = Db.column_count(stmt)
          while Db.step?(stmt)
            row = Array.new(ncols)
            i = 0
            while i < ncols
              row[i] = Db.column_value(stmt, i)
              i += 1
            end
            rows << row
          end
        ensure
          Db.finalize(stmt)
        end
        rows
      ensure
        Db.leave_slot if @slot != -1
      end
    end
  end
end

# Rails' `ActionText::Attachable.locate` through a custom locator (`GlobalID::Locator.use`, runtime/global_id_cruby.rb).
if defined?(ActionText::Attachable)
  module ActionText
    module Attachable
      class << self
        alias_method :_rh_generated_locate, :locate if method_defined?(:locate)

        def locate(model_name, id)
          app = GlobalID.app
          if (custom = GlobalID::Locator.find_locator(app))
            gid = GlobalID.new(URI::GID.build(app: app, model_name: model_name, model_id: id))
            begin
              return custom.locate(gid, {})
            rescue ActiveRecord::RecordNotFound
              return nil
            end
          end
          respond_to?(:_rh_generated_locate) ? _rh_generated_locate(model_name, id) : nil
        end
      end
    end
  end
end

# Memoize `Rails.env` (keyed by environment name), `Rails.application`, and
# `Rails::Application#config` on CRuby so stubs such as
# `Rails.env.stub(:development?, true)` and
# `Rails.application.config.stub(:enable_reloading, true)` target the live
# object read by app code, matching Rails.
if defined?(Rails)
  module Rails
    class << self
      def env
        name = self.env_name
        key = name.nil? || name.empty? ? "development" : name
        (@_cruby_envs ||= {})[key] ||= Env.new(key)
      end

      def application
        @_cruby_application ||= Application.new
      end
    end

    class Application
      def config
        @_cruby_config ||= FrameworkConfig.new
      end
    end
  end
end

module ActiveRecord
  class Connection
    def clear_query_cache
      if defined?(::Db) && ::Db.respond_to?(:query_cache_enabled?) && ::Db.query_cache_enabled?
        if ::Db.respond_to?(:empty_query_cache)
          ::Db.empty_query_cache
        else
          ::Db.query_cache_end
          ::Db.query_cache_begin
        end
      end
      nil
    end

    def uncached(&block)
      return nil unless block_given?
      ActiveRecord::Base.uncached(&block)
    end

    # Rails' `ActiveRecord::ConnectionAdapters::DatabaseStatements#select_one`:
    # returns the first row as a column-name Hash, or `nil` when no row matches.
    def select_one(sql, _name = nil)
      select_all(sql).to_a.first
    end

    def raw_connection
      bound_pool = if defined?(@__rh_pool) && @__rh_pool
        @__rh_pool
      elsif defined?(::Db) && ::Db.respond_to?(:active_db_pool)
        ::Db.active_db_pool
      end
      if bound_pool.nil? && defined?(::Db) && ::Db.respond_to?(:connection_slot) && ::Db.connection_slot(false) >= 0
        raise NotImplementedError, "raw_connection is not carried in an app that routes by role and shard"
      end
      RawConnection.new(bound_pool)
    end
  end

  # `db_cruby.rb` and `db_jruby.rb` define `Db.active_db_pool` / `active_db_pool=`,
  # while `db_pg.rb` (shared with Spinel) does not; provide the Fiber/Thread-scoped
  # fallback on CRuby so PostgreSQL trees can call `Db.active_db_pool` without
  # `NoMethodError` in `SecondaryPoolClassMethods` and `raw_connection`.
  if defined?(::Db) && !::Db.respond_to?(:active_db_pool)
    module ::Db
      def self.active_db_pool
        held = Fiber[:rh_active_db_pool]
        held && held[0].equal?(Thread.current) ? held[1] : nil
      end

      def self.active_db_pool=(pool)
        Fiber[:rh_active_db_pool] = pool.nil? ? nil : [Thread.current, pool].freeze
      end
    end
  end

  class RawConnection
    def initialize(pool = nil)
      @pool = pool
    end

    # SQLite3::Database#busy_handler_timeout= (milliseconds): forwards to the
    # bound/active CRuby SQLite3 connection handle when present so request-scoped
    # or task-scoped lock wait adjustments match Rails' SQLite3 adapter.
    def busy_handler_timeout=(milliseconds)
      ms = milliseconds.to_i
      dbh = _rh_target_dbh
      if dbh && dbh.respond_to?(:busy_handler_timeout=)
        dbh.busy_handler_timeout = ms
      elsif dbh && dbh.respond_to?(:busy_timeout=)
        dbh.busy_timeout = ms
      end
      @busy_handler_timeout = ms
    end
    alias_method :busy_timeout=, :busy_handler_timeout=

    def busy_handler_timeout
      @busy_handler_timeout
    end

    def transaction_active?
      _rh_with_bound_pool do
        dbh = _rh_target_dbh
        dbh && !dbh.closed? ? !!dbh.transaction_active? : false
      end
    end

    def execute(sql, *binds)
      _rh_with_bound_pool do
        Db.check_writable!(sql) if defined?(::Db) && ::Db.respond_to?(:check_writable!)
        Db.complete_before_write(sql.to_s) if defined?(::Db) && ::Db.respond_to?(:complete_before_write) && !sql.to_s.match?(/\A\s*SELECT\b/i)
        Db.empty_query_cache if defined?(::Db) && ::Db.respond_to?(:empty_query_cache)
        dbh = _rh_target_dbh
        raise "No active raw database connection" if dbh.nil?
        sql_s = sql.to_s
        b0 = sql_s.getbyte(0)
        if b0 && (b0 <= 32 || b0 == 65 || b0 == 97 || b0 == 45 || b0 == 47) &&
           (defined?(::Db::ATTACH_SQL_RE) ? ::Db::ATTACH_SQL_RE.match?(sql_s.b) : sql_s.match?(/\A\s*ATTACH\b/i))
          dbh.instance_variable_set(:@rh_has_attached_db, true)
          xreq = dbh.instance_variable_get(:@rh_xreq_qcache)
          xreq.clear unless xreq.nil?
        end
        begin
          binds.empty? ? dbh.execute(sql) : dbh.execute(sql, *binds)
        ensure
          Db.release_ended_txn(dbh) if @pool.nil? && defined?(::Db) && ::Db.respond_to?(:release_ended_txn)
        end
      end
    end

    private

    def _rh_with_bound_pool(&block)
      if @pool && @pool.respond_to?(:with_active_db)
        @pool.with_active_db(&block)
      elsif @pool == :primary && defined?(::Db) && ::Db.respond_to?(:with_primary_db)
        ::Db.with_primary_db(&block)
      else
        yield
      end
    end

    def _rh_target_dbh
      if @pool && @pool.respond_to?(:thread_handle)
        @pool.thread_handle
      elsif defined?(::Db) && ::Db.respond_to?(:current_dbh)
        ::Db.current_dbh
      end
    end
  end

  module RawConnectionPoolTransaction
    def exec_params(...)
      _rh_with_bound_pool { super }
    end

    def transaction(mode = :deferred)
      _rh_with_bound_pool do
        key = @pool ? @pool.object_id : :primary
        depths = (Fiber[:rh_raw_txn_depths] ||= {})
        raw_depth = depths[key].to_i
        if Db.transaction_open?
          name = "rh_raw_#{Db._txn_depth}_#{raw_depth}"
          Db.exec("SAVEPOINT #{name}")
          depths[key] = raw_depth + 1
          settled = false
          begin
            result = yield
            Db.exec("RELEASE SAVEPOINT #{name}")
            settled = true
            result
          rescue Exception
            RawConnection._rollback_savepoint(name)
            settled = true
            raise
          ensure
            if raw_depth == 0
              depths.delete(key)
            else
              depths[key] = raw_depth
            end
            unless settled
              begin
                if Thread.current.status == "aborting"
                  RawConnection._rollback_savepoint(name)
                else
                  Db.exec("RELEASE SAVEPOINT #{name}")
                end
              rescue StandardError
              end
            end
          end
        else
          Db.exec("BEGIN #{mode.to_s.upcase} TRANSACTION")
          depths[key] = raw_depth + 1
          settled = false
          begin
            result = yield
            Db.exec("COMMIT")
            settled = true
            result
          rescue Exception
            begin
              Db.exec("ROLLBACK")
            rescue StandardError
              # SQLite may have ended the transaction itself already.
            end
            settled = true
            raise
          ensure
            if raw_depth == 0
              depths.delete(key)
            else
              depths[key] = raw_depth
            end
            unless settled
              begin
                if Thread.current.status == "aborting"
                  Db.exec("ROLLBACK")
                else
                  Db.exec("COMMIT")
                end
              rescue StandardError
                # A COMMIT that fails (a deferred foreign key) leaves the transaction, and the writers' queue, held.
                begin
                  Db.exec("ROLLBACK")
                rescue StandardError
                end
              end
            end
          end
        end
      end
    end
  end
  RawConnection.prepend(RawConnectionPoolTransaction) unless RawConnection.ancestors.include?(RawConnectionPoolTransaction)

  module Type
    class Value
      def json_encoded?
        @json_coder || @type == :json
      end

      def deserialize(value)
        return nil if value.nil?
        return value.is_a?(::String) ? RoundhouseJsonColumn.load_hstore(value) : value if @type == :hstore
        if json_encoded?
          return value.is_a?(::String) ? RoundhouseJsonColumn.load(value) : value
        end
        case @type
        when :datetime, :time
          raw = value.is_a?(::Time) ? value : ActiveSupport.parse_db_time(value.to_s)
          ActiveSupport.present_db(raw)
        when :date
          ActiveSupport.cast_date(value)
        when :integer
          ActiveSupport.cast_integer(value)
        when :float
          ActiveSupport.cast_float(value)
        when :decimal
          ActiveSupport.cast_decimal(value)
        when :boolean
          ActiveSupport.cast_boolean(value)
        when :string, :text
          value.to_s
        else
          value
        end
      end

      def cast(value)
        deserialize(value)
      end
    end
  end

  # Parity methods on `ActiveRecord::ErrorDetail` so lowered `errors.where(...)`
  # and `errors.details[...]` consumers can inspect `.type`, `.options`, `.details`,
  # and hash-style `[:error]` / `pluck(:error)` on CRuby/JRuby.
  class ErrorDetail
    def type
      @symbolic ? @kind.to_sym : @kind
    end
    alias raw_type type

    def _set_options(raw_options)
      if raw_options.is_a?(Hash) && !raw_options.empty?
        opts = {}
        raw_options.each do |k, v|
          ks = k.to_s
          next if ks == "__value" || ks == "message"
          opts[ks.to_sym] = v
        end
        @options = opts
      else
        @options = {}
      end
      self
    end

    def options
      @options || {}
    end

    def details
      opts = @options
      opts && !opts.empty? ? { error: type }.merge(opts) : { error: type }
    end

    def [](key)
      case key
      when :error, "error", :type, "type" then type
      when :attribute, "attribute" then @attribute.to_sym
      when :message, "message" then @message
      when :full_message, "full_message" then @full_message
      else
        opts = @options
        opts ? opts[key.to_sym] : nil
      end
    end

    def fetch(key, *default, &block)
      case key
      when :error, "error", :type, "type" then type
      when :attribute, "attribute" then @attribute.to_sym
      when :message, "message" then @message
      when :full_message, "full_message" then @full_message
      else
        opts = @options
        return opts[key.to_sym] if opts && opts.key?(key.to_sym)
        return yield(key) if block
        return default[0] if default.length == 1
        raise ArgumentError, "wrong number of arguments (given #{default.length + 1}, expected 1..2)" if default.length > 1
        raise KeyError, "key not found: #{key.inspect}"
      end
    end

    def ==(other)
      return details == other if other.is_a?(Hash)
      super
    end

    def to_h
      details
    end

    def keys
      details.keys
    end

    def values
      details.values
    end

    def key?(key)
      details.key?(key)
    end
    alias has_key? key?
    alias include? key?

    def each(&block)
      details.each(&block)
    end
  end

  module DatabaseConfigurations
    # Rails' `ActiveRecord::DatabaseConfigurations::ConnectionUrlResolver`:
    # parses a `DATABASE_URL` string (`sqlite3:///path/to/db.sqlite3`,
    # `sqlite3:storage/dev.sqlite3`, `postgres://user:pass@host:5432/db?k=v`)
    # into a symbolized Hash matching `database.yml` configuration keys.
    class ConnectionUrlResolver
      def initialize(url)
        @url = url.to_s
      end

      def to_hash
        return {} if @url.empty?
        require "uri"
        if @url =~ /\A(sqlite3?):(\/{0,3})(.*)\z/i
          slashes = Regexp.last_match(2)
          raw_path = Regexp.last_match(3)
          path_part, query_part = raw_path.split("?", 2)
          db = if slashes == "///" || slashes == "/"
            "/#{path_part}"
          elsif slashes == "//" && path_part.start_with?("localhost/")
            "/#{path_part.delete_prefix("localhost/")}"
          else
            path_part
          end
          out = { adapter: "sqlite3", database: decode_component(db) }
          parse_query_into(query_part, out) if query_part
          return out
        end
        uri = URI.parse(@url)
        adapter = uri.scheme.to_s.tr("-", "_")
        adapter = "postgresql" if adapter == "postgres"
        out = {}
        out[:adapter] = adapter unless adapter.empty?
        db = decode_component(uri.path.to_s.sub(%r{\A/}, ""))
        out[:database] = db unless db.empty?
        host = uri.respond_to?(:hostname) ? uri.hostname : uri.host
        out[:host] = host if host && !host.empty?
        out[:port] = uri.port if uri.port
        out[:username] = decode_component(uri.user) if uri.user
        out[:password] = decode_component(uri.password) if uri.password
        parse_query_into(uri.query, out) if uri.query
        out
      end

      private

      def decode_component(value)
        if URI.respond_to?(:decode_uri_component)
          URI.decode_uri_component(value.to_s)
        else
          value.to_s.gsub(/%([0-9A-Fa-f]{2})/) { Regexp.last_match(1).hex.chr(Encoding::UTF_8) }
        end
      end

      def parse_query_into(query, out)
        query.to_s.split("&").each do |pair|
          next if pair.empty?
          k, v = pair.split("=", 2)
          next if k.nil? || k.empty?
          out[decode_component(k).to_sym] = v.nil? ? "" : decode_component(v)
        end
      end
    end
  end

  class Base
    def self.logger
      return @logger if instance_variable_defined?(:@logger)
      return superclass.logger if superclass.respond_to?(:logger) && superclass != Object
      defined?(::Rails) && ::Rails.respond_to?(:logger) ? ::Rails.logger : nil
    end

    def self.logger=(value)
      @logger = value
      if self == ActiveRecord::Base && defined?(Db) && Db.respond_to?(:ar_query_logger=)
        Db.ar_query_logger = value
      end
    end

    def self.filter_attributes
      if instance_variable_defined?(:@filter_attributes)
        @filter_attributes
      elsif superclass.respond_to?(:filter_attributes) && superclass != Object
        superclass.filter_attributes
      else
        []
      end
    end

    def self.filter_attributes=(attrs)
      @filter_attributes = Array(attrs)
      if defined?(Db) && Db.respond_to?(:register_filtered_table_columns)
        if self == ActiveRecord::Base || (respond_to?(:abstract_class?) && abstract_class?)
          if self == ActiveRecord::Base && Db.respond_to?(:global_filter_attributes=)
            Db.global_filter_attributes = @filter_attributes
          end
          if respond_to?(:descendants)
            descendants.each do |sub|
              next if sub == ActiveRecord::Base || (sub.respond_to?(:abstract_class?) && sub.abstract_class?)
              next if sub.instance_variable_defined?(:@filter_attributes)
              tbl = begin
                sub.table_name
              rescue StandardError, NotImplementedError
                nil
              end
              Db.register_filtered_table_columns(tbl, sub.filter_attributes, explicit_override: false) if tbl && !tbl.empty?
            end
          end
        else
          tbl = begin
            table_name
          rescue StandardError, NotImplementedError
            nil
          end
          Db.register_filtered_table_columns(tbl, @filter_attributes, explicit_override: true) if tbl && !tbl.empty?
        end
      end
      @filter_attributes
    end

    def inspect
      filters = self.class.filter_attributes
      return super if filters.nil? || filters.empty?
      attrs = attributes
      if defined?(ActiveSupport::ParameterFilter)
        pf = ActiveSupport::ParameterFilter.new(filters)
        filtered = pf.filter(attrs)
      else
        filtered = attrs.transform_values.with_index { |v, _| v }
        filters.each do |f|
          fs = f.to_s
          filtered.each_key { |k| filtered[k] = "[FILTERED]" if k.to_s.include?(fs) }
        end
      end
      pairs = filtered.map { |k, v| "#{k}: #{v == '[FILTERED]' ? '[FILTERED]' : v.inspect}" }.join(", ")
      "#<#{self.class.name} #{pairs}>"
    end

    def logger
      self.class.logger
    end

    class << self
      alias_method :_scalar_find, :find

      # Support Array and multi-ID `Model.find([1, 2])`, `Model.find([])`, and
      # `Model.find(1, 2)` via `Relation#find` while keeping single scalar IDs
      # on the direct fast path.
      def find(*ids)
        return _scalar_find(ids[0]) if ids.length == 1 && !ids[0].is_a?(Array)
        return _scalar_find(nil) if ids.empty?
        all.find(ids.length == 1 ? ids[0] : ids)
      end

      def attribute_names
        (schema_columns + schema_attribute_api_names).map(&:to_s).uniq
      end

      def quoted_table_name
        connection.quote_table_name(table_name)
      end

      alias_method :_shared_written_sql, :_written_sql

      # JSON-encode values written to `t.json` / `serialize ..., coder: JSON`
      # columns in bulk writes (`upsert`, `upsert_all`, `insert_all`, `update_all`)
      # so strings, numbers, booleans, arrays, and hashes round-trip as valid JSON.
      def _written_sql(column, value)
        if !value.nil? && !(defined?(::Arel::Nodes::Node) && value.is_a?(::Arel::Nodes::Node))
          col_type = type_for_attribute(column)
          if col_type && col_type.respond_to?(:json_encoded?) && col_type.json_encoded?
            return ActiveRecord.adapter.escape_value(col_type.serialize(value))
          end
        end
        _shared_written_sql(column, value)
      end
    end

    # Rails' `ActiveRecord::Base#to_json(options = nil)`: route Hash options
    # (`only:`, `except:`, `methods:`, `include:`) through `as_json(options)`
    # instead of forwarding them to `JSON::Ext::Generator::State#_configure`.
    def to_json(options = nil)
      if defined?(::JSON::State) && options.is_a?(::JSON::State)
        as_json.to_json(options)
      elsif options.is_a?(Hash)
        escape = options.key?(:escape) ? options[:escape] : true
        as_json_opts = options.key?(:escape) ? options.reject { |k, _| k == :escape } : options
        payload = as_json_opts.empty? ? as_json : as_json(as_json_opts)
        if escape == false
          ActiveSupport::JSON.encode_without_escape(payload)
        else
          ActiveSupport::JSON.encode(payload)
        end
      else
        ActiveSupport::JSON.encode(as_json)
      end
    end
  end
end

# Lazy dirty-tracking baseline for JSON / serialized columns on CRuby/JRuby:
# kept in the CRuby overlay so `ruby_overlay/runtime/json_column.rb` preserves
# exact method-surface parity with Spinel's `runtime/spinel/json_column.rb`.
module RoundhouseJsonColumn
  class RawBaseline
    attr_reader :raw

    def initialize(raw, mode, coder = nil, deterministic = false, support_unencrypted = nil, json_mode = nil)
      @raw = raw.is_a?(String) ? raw.dup : raw
      @mode = mode
      @coder = coder
      @deterministic = deterministic
      @support_unencrypted = support_unencrypted
      @json_mode = json_mode
    end

    def decode
      case @mode
      when :load
        RoundhouseJsonColumn.load(@raw)
      when :load_store
        RoundhouseJsonColumn.load_store(@raw)
      when :load_hstore
        RoundhouseJsonColumn.load_hstore(@raw)
      when :load_coded
        RoundhouseJsonColumn.load_coded(@coder, @raw)
      when :decrypt
        begin
          ActiveRecord::Encryption.decrypt_column(@raw, @deterministic, @support_unencrypted)
        rescue ActiveRecord::Encryption::Errors::Base
          @raw
        end
      when :decrypt_json
        plain = begin
          ActiveRecord::Encryption.decrypt_column(@raw, @deterministic, @support_unencrypted)
        rescue ActiveRecord::Encryption::Errors::Base
          return @raw
        end
        case @json_mode
        when :load
          RoundhouseJsonColumn.load(plain)
        when :load_store
          RoundhouseJsonColumn.load_store(plain)
        when :load_coded
          RoundhouseJsonColumn.load_coded(@coder, plain)
        else
          plain
        end
      end
    end
  end

  def self.raw_baseline(raw)
    return nil if raw.nil? || (raw.is_a?(String) && raw.empty?)
    RawBaseline.new(raw, :load)
  end

  def self.raw_store_baseline(raw)
    RawBaseline.new(raw, :load_store)
  end

  # `runtime/hstore_column`'s, given what a controller has: Rails writes the pairs of an `ActionController::Parameters`.
  module HstoreParameters
    def dump_hstore(value)
      super(value.respond_to?(:to_unsafe_h) ? value.to_unsafe_h : value)
    end
  end
  singleton_class.prepend(HstoreParameters)

  def self.raw_hstore_baseline(raw)
    raw.nil? ? nil : RawBaseline.new(raw, :load_hstore)
  end

  def self.raw_coded_baseline(coder, raw)
    RawBaseline.new(raw, :load_coded, coder)
  end

  def self.raw_encrypted_baseline(raw, deterministic, support_unencrypted)
    return nil if raw.nil?
    RawBaseline.new(raw, :decrypt, nil, deterministic, support_unencrypted)
  end

  def self.raw_encrypted_json_baseline(raw, deterministic, support_unencrypted, json_mode, coder = nil)
    RawBaseline.new(raw, :decrypt_json, coder, deterministic, support_unencrypted, json_mode)
  end

  def self.snap_value(value)
    value.is_a?(Array) ? value.dup : value
  end
end

module ActiveRecord
  class Base
    # Runtime fallback for dynamic `Model.normalize_value_for(attr, value)` calls
    # (when `attr` is not a compile-time symbol literal lowered by `normalizes.rs`).
    def self.normalize_value_for(name, value)
      meth = :"_normalize_#{name}"
      return public_send(meth, value) if respond_to?(meth)
      return value unless respond_to?(:schema_column_types)
      case schema_column_types[name.to_sym]
      when :integer, :bigint
        ActiveRecord::Type::Integer.new.cast(value)
      when :string, :text
        ActiveRecord::Type::String.new.cast(value)
      when :boolean
        value.nil? ? nil : ActiveSupport.cast_boolean(value)
      when :float
        return nil if value.nil? || (value.is_a?(String) && value.strip.empty?)
        value.respond_to?(:to_f) ? value.to_f : value
      when :decimal
        return nil if value.nil? || (value.is_a?(String) && value.strip.empty?)
        defined?(BigDecimal) ? (value.is_a?(BigDecimal) ? value : BigDecimal(value.to_s)) : value.to_f
      else
        value
      end
    end
  end

  class Connection
    def clear_cache!
      if defined?(Db)
        if Db.respond_to?(:empty_query_cache)
          Db.empty_query_cache
        elsif Db.respond_to?(:query_cache_enabled?) && Db.query_cache_enabled?
          Db.query_cache_end
          Db.query_cache_begin
        end
      end
      nil
    end
  end

  module ConnectionAdapters
    class SQLite3Adapter
      attr_reader :raw_connection

      def initialize(config = {})
        require "sqlite3"
        cfg = config.is_a?(Hash) ? config : {}
        @config = cfg
        if cfg.key?(:raw_connection) && !cfg[:raw_connection].nil?
          @raw_connection = cfg[:raw_connection]
          @__rh_lease_pool = cfg[:lease_pool]
          @__rh_pooled = true
          return
        end
        @__rh_lease_pool = nil
        @__rh_pooled = false
        db_opt = cfg[:database] || cfg["database"] || ":memory:"
        raw_db = db_opt.to_s
        @raw_connection = if raw_db == ":memory:"
          ::SQLite3::Database.new(":memory:")
        elsif raw_db.start_with?("file:")
          query = raw_db.split("?", 2)[1].to_s
          mode_param = query.split("&").find { |p| p.start_with?("mode=") }
          mode = mode_param ? mode_param.split("=", 2)[1] : nil
          flags = case mode
                  when "ro"
                    ::SQLite3::Constants::Open::READONLY | ::SQLite3::Constants::Open::URI
                  when "rw"
                    ::SQLite3::Constants::Open::READWRITE | ::SQLite3::Constants::Open::URI
                  else
                    ::SQLite3::Constants::Open::READWRITE | ::SQLite3::Constants::Open::CREATE | ::SQLite3::Constants::Open::URI
                  end
          ::SQLite3::Database.new(raw_db, flags: flags)
        else
          resolved = self.class.resolve_path(db_opt)
          if defined?(::SqliteAdapter) && ::SqliteAdapter.respond_to?(:create_parent_directory)
            ::SqliteAdapter.create_parent_directory(resolved)
          else
            require "fileutils"
            dir = File.dirname(resolved)
            FileUtils.mkdir_p(dir) unless dir.empty? || dir == "." || Dir.exist?(dir)
          end
          ::SQLite3::Database.new(resolved)
        end
        timeout = cfg.key?(:timeout) ? cfg[:timeout] : cfg["timeout"]
        if !timeout.nil?
          ms = timeout.is_a?(Integer) ? timeout : Integer(timeout.to_s, 10, exception: false)
          if !ms.nil? && ms >= 0
            if @raw_connection.respond_to?(:busy_handler_timeout=)
              @raw_connection.busy_handler_timeout = ms
            elsif @raw_connection.respond_to?(:busy_timeout=)
              @raw_connection.busy_timeout = ms
            end
          end
        end
        pragmas = cfg[:pragmas] || cfg["pragmas"]
        explicit_fk = pragmas.is_a?(Hash) && (pragmas.key?(:foreign_keys) || pragmas.key?("foreign_keys"))
        execute("PRAGMA foreign_keys = ON") unless explicit_fk
        if pragmas.is_a?(Hash)
          pragmas.each do |k, v|
            next if v.nil?
            key = k.to_s
            next unless /\A[a-zA-Z0-9_]+\z/.match?(key)
            val = case v
                  when true then "ON"
                  when false then "OFF"
                  when Integer, Float then v.to_s
                  else "'#{v.to_s.gsub("'", "''")}'"
                  end
            execute("PRAGMA #{key} = #{val}")
          end
        end
      end

      def active?
        !@raw_connection.nil? && !@raw_connection.closed?
      end

      def _rh_mutating_sql?(sql)
        s = sql.to_s
        return false if s.match?(/\A\s*(?:SELECT|EXPLAIN)\b/i)
        return false if s.match?(/\A\s*PRAGMA\s+[A-Za-z0-9_]+\s*(?:\([^)]*\))?\s*;?\s*\z/i)
        true
      end

      def _rh_prepare_pooled_mutation!(sql)
        return unless @__rh_pooled && defined?(::Db) && _rh_mutating_sql?(sql)
        s = sql.to_s
        ::Db.complete_before_write(s) if ::Db.respond_to?(:complete_before_write)
        ::Db.empty_query_cache if ::Db.respond_to?(:empty_query_cache)
      end

      def _rh_invalidate_pooled_query_cache!(sql)
        return unless @__rh_pooled && defined?(::Db) && ::Db.respond_to?(:empty_query_cache)
        return unless _rh_mutating_sql?(sql)
        ::Db.empty_query_cache
      end

      def execute(sql)
        _rh_prepare_pooled_mutation!(sql)
        res = @raw_connection.execute(sql.to_s)
        _rh_invalidate_pooled_query_cache!(sql)
        res
      rescue ::SQLite3::Exception => e
        raise ActiveRecord::StatementInvalid, e.message
      end

      def exec_query(sql, _name = "SQL", binds = [], prepare: false)
        _rh_prepare_pooled_mutation!(sql)
        bind_vals = Array(binds).map do |b|
          if b.respond_to?(:value_for_database)
            b.value_for_database
          elsif b.respond_to?(:value)
            b.value
          else
            b
          end
        end
        changes_before = @raw_connection.total_changes
        stmt = @raw_connection.prepare(sql.to_s)
        cols = []
        raw_rows = []
        begin
          cols = stmt.columns.map(&:to_s)
          result_set = bind_vals.empty? ? stmt.execute : stmt.execute(*bind_vals)
          raw_rows = result_set.to_a
        ensure
          stmt.close
        end
        _rh_invalidate_pooled_query_cache!(sql)
        affected = cols.empty? ? (@raw_connection.total_changes > changes_before ? @raw_connection.changes : 0) : -1
        ActiveRecord::Result._from_positional(cols, raw_rows, affected)
      rescue ::SQLite3::Exception => e
        raise ActiveRecord::StatementInvalid, e.message
      end

      def select_rows(sql)
        execute(sql)
      end

      def select_value(sql)
        rows = execute(sql)
        rows.is_a?(Array) && rows.first.is_a?(Array) ? rows.first.first : nil
      end

      def quote(value)
        case value
        when nil then "NULL"
        when true then "1"
        when false then "0"
        when Integer, Float then value.to_s
        when BigDecimal then value.to_s("F")
        else "'#{value.to_s.gsub("'", "''")}'"
        end
      end

      def transaction(requires_new: false, **_opts)
        @__txn_depth ||= 0
        nested = @__txn_depth > 0
        if nested && requires_new
          sp = "rh_sp_#{@__txn_depth}"
          execute("SAVEPOINT #{sp}")
          @__txn_depth += 1
          settled = false
          begin
            result = yield
            execute("RELEASE SAVEPOINT #{sp}")
            settled = true
            result
          rescue ActiveRecord::Rollback
            execute("ROLLBACK TO SAVEPOINT #{sp}")
            execute("RELEASE SAVEPOINT #{sp}")
            settled = true
            nil
          rescue Exception
            execute("ROLLBACK TO SAVEPOINT #{sp}") rescue nil
            execute("RELEASE SAVEPOINT #{sp}") rescue nil
            settled = true
            raise
          ensure
            begin
              unless settled
                if defined?(::Db) && ::Db.respond_to?(:thread_aborting?) && ::Db.thread_aborting?
                  execute("ROLLBACK TO SAVEPOINT #{sp}") rescue nil
                  execute("RELEASE SAVEPOINT #{sp}") rescue nil
                else
                  begin
                    execute("RELEASE SAVEPOINT #{sp}")
                  rescue Exception
                    execute("ROLLBACK TO SAVEPOINT #{sp}") rescue nil
                    execute("RELEASE SAVEPOINT #{sp}") rescue nil
                    raise
                  end
                end
              end
            ensure
              @__txn_depth -= 1
            end
          end
        elsif nested
          begin
            yield
          rescue ActiveRecord::Rollback
            nil
          end
        else
          execute("BEGIN")
          @__txn_depth += 1
          settled = false
          begin
            result = yield
            execute("COMMIT")
            settled = true
            result
          rescue ActiveRecord::Rollback
            execute("ROLLBACK")
            settled = true
            nil
          rescue Exception
            execute("ROLLBACK") rescue nil
            settled = true
            raise
          ensure
            begin
              unless settled
                if defined?(::Db) && ::Db.respond_to?(:thread_aborting?) && ::Db.thread_aborting?
                  execute("ROLLBACK") rescue nil
                else
                  begin
                    execute("COMMIT")
                  rescue Exception
                    execute("ROLLBACK") rescue nil
                    raise
                  end
                end
              end
            ensure
              @__txn_depth -= 1
            end
          end
        end
      end

      def clear_cache!
        ::Db.empty_query_cache if @__rh_pooled && defined?(::Db) && ::Db.respond_to?(:empty_query_cache)
        nil
      end

      def _rh_release_to_pool!
        return unless @__rh_pooled
        conn = @raw_connection
        lease_pool = @__rh_lease_pool
        @raw_connection = nil
        @__rh_lease_pool = nil
        @__rh_pooled = false
        Db.checkin_raw_handle(conn, lease_pool) if defined?(Db) && Db.respond_to?(:checkin_raw_handle)
        nil
      end

      def disconnect!
        return if @__rh_pooled
        return if @raw_connection.nil? || @raw_connection.closed?
        @raw_connection.close
      end
    end

    class DbPool
      def checkout
        if defined?(Db) && Db.respond_to?(:checkout_raw_handle)
          h, lease_pool = Db.checkout_raw_handle
          return SQLite3Adapter.new(raw_connection: h, lease_pool: lease_pool) if h
        end
        SQLite3Adapter.new(database: Db.database_path, timeout: 5000)
      end

      def checkin(conn)
        if conn.is_a?(SQLite3Adapter)
          if conn.instance_variable_get(:@__rh_pooled)
            conn._rh_release_to_pool!
          else
            conn.disconnect!
          end
        end
        nil
      end

      def disconnect!
        nil
      end

      def with_connection
        if defined?(Db) && !Db.in_lease?
          Db.with_connection { yield ActiveRecord::Base.connection }
        else
          yield ActiveRecord::Base.connection
        end
      end
    end
  end

  # Honor `travel_to` / `ActiveSupport.db_now` in bulk `upsert_all`/`insert_all`
  # timestamp stamping (matching Rails' `InsertAll`, which passes Ruby's
  # `Time.current` formatted as a SQL literal instead of SQLite's `'NOW'`).
  class Base
    def persisted?
      @persisted && !@destroyed
    end

    def new_record?
      !@persisted && !@destroyed
    end

    def self._rh_normalize_condition(value, &normalizer)
      if value.is_a?(Range)
        b = value.begin.nil? ? nil : normalizer.call(value.begin)
        e = value.end.nil? ? nil : normalizer.call(value.end)
        Range.new(b, e, value.exclude_end?)
      elsif value.is_a?(Array)
        value.map { |item| item.nil? ? nil : normalizer.call(item) }
      else
        normalizer.call(value)
      end
    end

    def self._database_now_sql
      ActiveRecord.adapter.escape_value(ActiveSupport.db_now)
    end
  end
end

if defined?(ActiveRecord::Base) && !ActiveRecord::Base.respond_to?(:combine_signed_id_purposes)
  class ActiveRecord::Base
    def self.combine_signed_id_purposes(purpose)
      base_name = respond_to?(:base_class) ? base_class.name.to_s : name.to_s
      underscored = base_name.respond_to?(:underscore) ? base_name.underscore : base_name.downcase
      [underscored, purpose.to_s].reject { |s| s.match?(/\A[[:space:]]*\z/) }.join("/")
    end
  end
end

# Rails' `ActionDispatch::ExceptionWrapper.status_code_for_exception`: maps
# standard Rails exception class names (walking superclasses) to HTTP status
# codes, defaulting to 500.
module ActionDispatch
  class ExceptionWrapper
    RESCUE_STATUS_CODES = {
      "ActionController::RoutingError" => 404,
      "AbstractController::ActionNotFound" => 404,
      "ActionController::MethodNotAllowed" => 405,
      "ActionController::UnknownHttpMethod" => 405,
      "ActionController::NotImplemented" => 501,
      "ActionController::UnknownFormat" => 406,
      "ActionDispatch::Http::MimeNegotiation::InvalidType" => 406,
      "ActionController::MissingExactTemplate" => 406,
      "ActionController::InvalidAuthenticityToken" => 422,
      "ActionController::InvalidCrossOriginRequest" => 422,
      "ActionDispatch::Http::Parameters::ParseError" => 400,
      "ActionController::BadRequest" => 400,
      "ActionController::ParameterMissing" => 400,
      "Rack::QueryParser::ParameterTypeError" => 400,
      "Rack::QueryParser::InvalidParameterError" => 400,
      "ActiveRecord::RecordNotFound" => 404,
      "ActiveRecord::StaleObjectError" => 409,
      "ActiveRecord::RecordInvalid" => 422,
      "ActiveRecord::RecordNotSaved" => 422,
      "ActiveRecord::StrictLoadingViolationError" => 422,
    }.freeze

    def self.status_code_for_exception(class_name)
      name = class_name.to_s
      return RESCUE_STATUS_CODES[name] if RESCUE_STATUS_CODES.key?(name)
      klass = begin
        Object.const_get(name)
      rescue NameError
        nil
      end
      while klass.is_a?(Class)
        code = RESCUE_STATUS_CODES[klass.name]
        return code if code
        klass = klass.superclass
      end
      500
    end
  end unless const_defined?(:ExceptionWrapper, false)
end

if defined?(ActiveSupport) && ActiveSupport.respond_to?(:error_detail)
  module ActiveSupportErrorDetailOptionsCruby
    def error_detail(name, kind, message, options, site, names, overrides, before, between, after)
      detail = super
      detail._set_options(options) if detail.respond_to?(:_set_options)
      detail
    end
  end
  ActiveSupport.singleton_class.prepend(ActiveSupportErrorDetailOptionsCruby)
end
