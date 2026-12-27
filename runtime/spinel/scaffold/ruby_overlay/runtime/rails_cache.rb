# frozen_string_literal: true

# CRuby overlay: a REAL in-memory cache store behind `Rails.cache`,
# replacing the shared runtime's no-op (runtime/rails.rb — correct but
# recomputes every fetch). Lobsters caches its heaviest work through
# Rails.cache (`users_tree_*` 24h, front-page `stories *` 45s, `story *`
# 60s, per-user `unread_replies` 2min), so a no-op store isn't a missing
# optimization, it's a different program than the one Rails runs.
#
# Semantics mirror ActiveSupport::Cache::MemoryStore:
#   * DupCoder: bare Strings are dup'd on write AND read (mutation-safe
#     without Marshal cost — cached page fragments are big strings);
#     everything else Marshal round-trips so each hit gets a fresh object
#     graph (a cached AR row mutated by one request must not leak into
#     the next).
#   * `expires_in:` accepts Integer seconds or ActiveSupport::Duration
#     (both appear in lobsters); expiry checked lazily on read.
#
# Process-local by design: the CRuby serving shape is one process (Puma
# workers=0), matching MemoryStore's own scope. Thread-safety: 32 shards
# keyed the same way as Spinel's `runtime/spinel/fragment_cache.rb`
# (`shard_of` hashes the tail bytes of fragment keys so a room page's
# messages fan out instead of colliding on a shared `views/…` prefix).
# Writes / RMW / eviction take the per-shard Mutex; `read_str` of a
# live frozen String is RCU — Hash#[] under the MRI GVL is atomic, and
# each entry is replaced as a whole `[encoded, expires_at]` pair, so a
# reader never sees a torn value/expiry mix and the hot fragment path
# does not serialize every Puma thread on one process lock.
#
# CRuby-only (overlay, not runtime/ruby): Marshal/Mutex/Time-based
# eviction are exactly the is_a?-dispatching dynamic shapes the shared
# runtime's typing bar excludes; other targets keep the no-op until
# their lobsters turn.
#
# TWO STORES ANSWER `Rails.cache`, and every method the compiler emits
# a call to has to exist on BOTH — this one and the shared runtime's
# `Rails::Cache`. `read_str`/`write_str` landed on the shared one first
# and every campfire page 500'd here with `undefined method 'read_str'
# for an instance of Rails::MemoryStore`, which is the cache's version
# of the dual-runtime parity rule the Db shims carry
# ([[feedback_dual_runtime_parity]]).
module Rails
  def self.cache
    @cache_store ||= MemoryStore.new
  end

  def self.cache=(store)
    @cache_store = store
  end

  class MemoryStore
    # Match Spinel's fragment store: more shards than typical Puma
    # threads, same hash so a room page's keys spread the same way.
    SHARD_COUNT = 32
    # Cap per-shard entries (32,768 total) so ephemeral keys (e.g., per-IP
    # rate-limit counters) cannot grow process RSS without bound.
    MAX_ENTRIES_PER_SHARD = 1024
    # Depth cap for zero-copy immutable / plain-graph copy fast-paths; deeper or
    # cyclic/custom graphs fall back cleanly to Marshal.
    FAST_PATH_MAX_DEPTH = 32
    # Default 512 MiB process-local cache budget (16 MiB/shard across 32 shards)
    # so large structured entries avoid cross-shard `@oversized_active` coordination,
    # overridable via `MemoryStore.new(size: bytes)` or `ENV["ROUNDHOUSE_CACHE_BYTES"]`.
    DEFAULT_MAX_BYTES = 512 * 1024 * 1024

    # Bound core reflection and allocation helpers so `Data.define(:class, :is_a?, ...)`
    # member readers or post-write constructor overrides cannot break reflection or decode.
    KERNEL_CLASS = ::Kernel.instance_method(:class)
    KERNEL_IS_A = ::Kernel.instance_method(:is_a?)
    KERNEL_FROZEN = ::Kernel.instance_method(:frozen?)
    KERNEL_FREEZE = ::Kernel.instance_method(:freeze)
    KERNEL_IVARS = ::Kernel.instance_method(:instance_variables)
    KERNEL_SINGLETON_METHODS = ::Kernel.instance_method(:singleton_methods)
    KERNEL_RESPOND_TO = ::Kernel.instance_method(:respond_to?)
    CLASS_ALLOCATE = ::Class.instance_method(:allocate)
    DATA_DECONSTRUCT = defined?(::Data) ? ::Data.instance_method(:deconstruct) : nil
    DATA_DECONSTRUCT_KEYS = defined?(::Data) ? ::Data.instance_method(:deconstruct_keys) : nil
    DATA_INITIALIZE = defined?(::Data) ? ::Data.instance_method(:initialize) : nil
    DATA_NEW_PARAMS = [[:rest]].freeze
    # Not any frozen part: under about eight Strings or `Data` in it, Marshal copies the whole faster than the walk in Ruby
    # rebuilds the one `Data` around it (200 small ones took 87 ms to read with Marshal and 432 ms with the walk).
    MIN_SHARED_NODES = 16

    # Wrapper for deeply-immutable values (primitives, frozen Strings/SafeStrings/
    # Times/Dates, deeply frozen plain Arrays/Hashes/Data) returned zero-copy on read.
    class ImmutableBox
      attr_reader :value, :bytes
      def initialize(value, bytes = 64)
        @value = value
        @bytes = bytes
      end
    end

    # Wrapper for acyclic plain mutable Ruby graphs (Array/Hash/String/
    # Time/Date/primitives) duplicated directly without Marshal overhead.
    # `immutable_nodes` records maximal deeply-immutable container subtrees discovered
    # on write so reads return those subtrees zero-copy without re-traversing them.
    class CopyBox
      attr_reader :value, :immutable_nodes, :bytes
      def initialize(value, immutable_nodes = nil, bytes = 64)
        @value = value
        @immutable_nodes = immutable_nodes
        @bytes = bytes
      end
    end

    def initialize(options = nil)
      raw_size = if options.is_a?(Hash)
        options.key?(:size) ? options[:size] : options["size"]
      end
      raw_size = ENV["ROUNDHOUSE_CACHE_BYTES"] if raw_size.nil?
      parsed = raw_size.nil? ? DEFAULT_MAX_BYTES : raw_size.to_i
      @max_bytes = parsed > 0 ? parsed : DEFAULT_MAX_BYTES
      @max_bytes_per_shard = [@max_bytes / SHARD_COUNT, 1].max
      @shards = []
      @mutexes = []
      @shard_bytes = Array.new(SHARD_COUNT, 0)
      @oversized_mutex = Mutex.new
      @oversized_active = false
      @evict_cursor = 0
      i = 0
      while i < SHARD_COUNT
        @shards.push({})
        @mutexes.push(Mutex.new)
        i += 1
      end
    end

    def _rh_total_bytes
      total = 0
      s = 0
      while s < SHARD_COUNT
        @mutexes[s].synchronize { total += @shard_bytes[s] }
        s += 1
      end
      total
    end

    def fetch(key, opts = nil)
      force = !opts.nil? && opts[:force]
      unless block_given?
        raise ArgumentError, "Missing block: Calling `Cache#fetch` with `force: true` requires a block." if force
        return read(key, opts)
      end
      unless force
        encoded = live_encoded(entry_key(key, opts), entry_version(key, opts))
        return decode(encoded) unless encoded.nil?
      end
      write_options = WriteOptions.new(opts.nil? ? {} : opts.dup)
      value = yield(key, write_options)
      write(key, value, write_options.to_h) unless value.nil? && !opts.nil? && opts[:skip_nil]
      value
    end

    # What `fetch` hands its block second, to set the expiry from the value.
    class WriteOptions
      def initialize(options) = @options = options
      def to_h = @options
      def version = @options[:version]
      def version=(version)
        @options[:version] = version
      end
      def expires_in = @options[:expires_in]
      def expires_in=(expires_in)
        @options.delete(:expires_at)
        @options[:expires_in] = expires_in
      end
      def expires_at = @options[:expires_at]
      def expires_at=(expires_at)
        @options.delete(:expires_in)
        @options[:expires_at] = expires_at
      end
    end

    # The typed seam `src/lower/rails_cache.rs` rewrites provably-String
    # fetch sites to, so one lowering serves every ruby-family target.
    # Here it is a thin delegate: this store already holds any value and
    # dups Strings on both sides, which is what the typed half gives up.
    def fetch_str(key, ttl, &block)
      fetch(key, ttl.to_i > 0 ? { expires_in: ttl.to_i } : {}, &block)
    end

    # The BLOCK-FREE half of the same seam, which a view's `<% cache %>`
    # lowers to (`lower::view_to_library::walker`): read, render into
    # the site's own accumulator on a miss, write. A block there would
    # have to capture the accumulator, and on the AOT lane a captured
    # block dissolves into a heap poly proc (matz/spinel#4245).
    #
    # Thin delegates, as `fetch_str` above is — `write` still dups the
    # String into the store. `read_str` does NOT dup on the way out:
    # a view's `<% cache %>` only appends the hit (`io << hit`), and a
    # campfire room page is ~40 message fragments. DupCoder's read-side
    # copy was 40 extra 2–5 KB allocations per wrk GET that shared
    # nothing with mutation safety, because the stored copy is already
    # isolated by the write-side dup. A non-String under that key is a
    # MISS rather than a TypeError at the append, and the write that
    # follows corrects it. `read` (the untyped half) still dups, so a
    # caller that mutates a fetched String cannot corrupt the store.
    #
    # Hot path is lock-free (RCU): see the class header. Expired entries
    # re-check under the shard Mutex before delete so a write that lands
    # between the first observation and eviction is not discarded.
    def read_str(key)
      k = key.to_s
      s = shard_of(k)
      entry = @shards[s][k]
      return nil if entry.nil?
      encoded = expired?(entry) ? live_encoded_after_expiry_recheck(s, k) : entry[0]
      encoded.is_a?(String) ? encoded : nil
    end

    def write_str(key, value, ttl)
      # Dup into the store, then freeze that copy. The caller's
      # accumulator stays mutable; the stored fragment is shared
      # across hits without a read-side dup.
      s_val = (value.is_a?(String) ? value.dup : value.to_s).freeze
      expires_at = ttl.to_i > 0 ? monotonic_now + ttl.to_i : nil
      k = key.to_s
      shard = shard_of(k)
      entry_bytes = estimate_entry_bytes(k, s_val)
      if @oversized_active || entry_bytes > @max_bytes_per_shard
        store_coordinated_in_shard(shard, k, s_val, expires_at, nil, entry_bytes, false)
      else
        need_coordinated = false
        @mutexes[shard].synchronize do
          if @oversized_active
            need_coordinated = true
          else
            store_in_shard(shard, k, s_val, expires_at, nil, entry_bytes)
          end
        end
        store_coordinated_in_shard(shard, k, s_val, expires_at, nil, entry_bytes, false) if need_coordinated
      end
      s_val
    end

    # The counter behind `rate_limit` (`ActionController::RateLimiter`),
    # the third method of the typed seam: the first increment in a
    # window writes the entry with `ttl` to live and every later one
    # keeps that expiry, as MemoryStore#increment does. Under the
    # shard Mutex, read-modify-write, so two Puma threads counting the
    # same key do not both see the old value.
    def increment_str(key, amount, ttl)
      k = key.to_s
      s = shard_of(k)
      return increment_coordinated(s, k, amount, ttl) if @oversized_active
      need_coordinated = false
      result = @mutexes[s].synchronize do
        if @oversized_active
          need_coordinated = true
          nil
        else
          entry = @shards[s][k]
          if entry && !expired?(entry)
            n = decode(entry[0]).to_i + amount
            box = ImmutableBox.new(n, n.is_a?(Integer) ? n.size : 8)
            entry_bytes = estimate_entry_bytes(k, box)
            if entry_bytes > @max_bytes_per_shard
              need_coordinated = true
              nil
            else
              store_in_shard(s, k, box, entry[1], entry[2], entry_bytes)
              n
            end
          else
            box = ImmutableBox.new(amount, amount.is_a?(Integer) ? amount.size : 8)
            entry_bytes = estimate_entry_bytes(k, box)
            if entry_bytes > @max_bytes_per_shard
              need_coordinated = true
              nil
            else
              expires_at = ttl.to_i > 0 ? monotonic_now + ttl.to_i : nil
              store_in_shard(s, k, box, expires_at, nil, entry_bytes)
              amount
            end
          end
        end
      end
      need_coordinated ? increment_coordinated(s, k, amount, ttl) : result
    end

    # Rails' `increment(name, amount = 1, expires_in:)`, the call
    # `rate_limit` makes on the controller's `cache_store`.
    def increment(key, amount = 1, expires_in: 0, **options)
      increment_str(entry_key(key, options), amount, expires_in.to_i)
    end

    def decrement(key, amount = 1, expires_in: 0, **options)
      increment_str(entry_key(key, options), -amount, expires_in.to_i)
    end

    def read(key, opts = nil)
      encoded = live_encoded(entry_key(key, opts), entry_version(key, opts))
      encoded.nil? ? nil : decode(encoded)
    end

    def write(key, value, opts = nil)
      expires_at = nil
      unless opts.nil?
        ttl = opts[:expires_in]
        expires_at = ttl ? monotonic_now + ttl.to_f : opts[:expires_at]&.to_f
      end
      # Freeze plain Strings and SafeStrings so `read_str` can hand them back
      # without a copy while `read` still dups. Deeply immutable graphs
      # (including plain `Data` instances) avoid Marshal and read zero-copy;
      # plain mutable Array/Hash graphs and mixed `Data` graphs carrying
      # large deeply immutable subtrees copy directly without
      # Marshal; mutable `Data` without a large frozen subtree, Struct, records, and
      # custom classes stay on Marshal (Marshal copies them in C faster than a
      # Ruby walk).
      encoded = encode(value)
      k = entry_key(key, opts)
      version = entry_version(key, opts)
      s = shard_of(k)
      entry_bytes = estimate_entry_bytes(k, encoded)
      unless_exist = !opts.nil? && !!opts[:unless_exist]
      if @oversized_active || entry_bytes > @max_bytes_per_shard
        return store_coordinated_in_shard(s, k, encoded, expires_at, version, entry_bytes, unless_exist)
      end
      need_coordinated = false
      stored = false
      @mutexes[s].synchronize do
        if @oversized_active
          need_coordinated = true
        elsif unless_exist
          entry = @shards[s][k]
          if entry.nil? || expired?(entry)
            stored = store_in_shard(s, k, encoded, expires_at, version, entry_bytes)
          end
        else
          stored = store_in_shard(s, k, encoded, expires_at, version, entry_bytes)
        end
      end
      if need_coordinated
        return store_coordinated_in_shard(s, k, encoded, expires_at, version, entry_bytes, unless_exist)
      end
      stored
    end

    def store_in_shard(shard, key, encoded, expires_at, version = nil, entry_bytes = nil)
      bucket = @shards[shard]
      entry_bytes = estimate_entry_bytes(key, encoded) if entry_bytes.nil?
      if (old = bucket.delete(key))
        @shard_bytes[shard] = [@shard_bytes[shard] - old[3].to_i, 0].max
      end
      return false if entry_bytes > @max_bytes_per_shard
      if bucket.size >= MAX_ENTRIES_PER_SHARD ||
         (@shard_bytes[shard] + entry_bytes > @max_bytes_per_shard && !bucket.empty?)
        now = monotonic_now
        bucket.delete_if do |_k, v|
          if !v[1].nil? && now >= v[1]
            @shard_bytes[shard] -= v[3].to_i
            true
          else
            false
          end
        end
        while bucket.size >= MAX_ENTRIES_PER_SHARD ||
              (@shard_bytes[shard] + entry_bytes > @max_bytes_per_shard && !bucket.empty?)
          _ek, ev = bucket.shift
          @shard_bytes[shard] -= ev[3].to_i
        end
        @shard_bytes[shard] = 0 if @shard_bytes[shard] < 0
      end
      bucket[key] = [encoded, expires_at, version, entry_bytes]
      @shard_bytes[shard] += entry_bytes
      true
    end
    private :store_in_shard

    # Coordinated global admission when an entry exceeds a single shard's share
    # (`@max_bytes_per_shard`) or while any shard currently borrows beyond its
    # share (`@oversized_active`). Acquires `@oversized_mutex` outside all shard
    # mutexes (strict lock ordering: `@oversized_mutex` -> `@mutexes[s]`).
    # Normal writes pay only an unlocked boolean check plus a recheck under
    # their own shard lock when no oversized entry is active, staying lock-free
    # across shards while preserving strict aggregate `@max_bytes`, atomic
    # `unless_exist`, and atomic `increment_str` when oversized entries exist.
    def store_coordinated_in_shard(shard, key, encoded, expires_at, version, entry_bytes, unless_exist)
      @oversized_mutex.synchronize do
        @oversized_active = true
        admit_coordinated_locked(shard, key, encoded, expires_at, version, entry_bytes, unless_exist)
      end
    end
    private :store_coordinated_in_shard

    def increment_coordinated(shard, key, amount, ttl)
      @oversized_mutex.synchronize do
        @oversized_active = true
        n = nil
        box = nil
        expires_at = nil
        version = nil
        entry_bytes = nil
        @mutexes[shard].synchronize do
          entry = @shards[shard][key]
          if entry && !expired?(entry)
            n = decode(entry[0]).to_i + amount
            expires_at = entry[1]
            version = entry[2]
          else
            n = amount
            expires_at = ttl.to_i > 0 ? monotonic_now + ttl.to_i : nil
            version = nil
          end
          box = ImmutableBox.new(n, n.is_a?(Integer) ? n.size : 8)
          entry_bytes = estimate_entry_bytes(key, box)
        end
        admit_coordinated_locked(shard, key, box, expires_at, version, entry_bytes, false)
        n
      end
    end
    private :increment_coordinated

    def admit_coordinated_locked(shard, key, encoded, expires_at, version, entry_bytes, unless_exist)
      if entry_bytes > @max_bytes
        unless unless_exist
          @mutexes[shard].synchronize do
            if (old = @shards[shard].delete(key))
              @shard_bytes[shard] = [@shard_bytes[shard] - old[3].to_i, 0].max
            end
          end
        end
        refresh_oversized_active_locked
        return false
      end
      total = 0
      already_live = false
      s = 0
      while s < SHARD_COUNT
        @mutexes[s].synchronize do
          if s == shard
            if unless_exist
              entry = @shards[s][key]
              if !entry.nil? && !expired?(entry)
                already_live = true
              elsif entry
                @shards[s].delete(key)
                @shard_bytes[s] = [@shard_bytes[s] - entry[3].to_i, 0].max
              end
            elsif (old = @shards[s].delete(key))
              @shard_bytes[s] = [@shard_bytes[s] - old[3].to_i, 0].max
            end
          end
          total += @shard_bytes[s]
        end
        if already_live
          refresh_oversized_active_locked
          return false
        end
        s += 1
      end
      if total + entry_bytes > @max_bytes
        now = monotonic_now
        s = 0
        while s < SHARD_COUNT && total + entry_bytes > @max_bytes
          @mutexes[s].synchronize do
            b = @shards[s]
            b.delete_if do |_k, v|
              if !v[1].nil? && now >= v[1]
                @shard_bytes[s] -= v[3].to_i
                total -= v[3].to_i
                true
              else
                false
              end
            end
            @shard_bytes[s] = 0 if @shard_bytes[s] < 0
          end
          s += 1
        end
        while total + entry_bytes > @max_bytes
          evicted_any = false
          i = 0
          while i < SHARD_COUNT && total + entry_bytes > @max_bytes
            s = (@evict_cursor + i) & (SHARD_COUNT - 1)
            @mutexes[s].synchronize do
              b = @shards[s]
              unless b.empty?
                _ek, ev = b.shift
                @shard_bytes[s] = [@shard_bytes[s] - ev[3].to_i, 0].max
                total -= ev[3].to_i
                evicted_any = true
              end
            end
            if total + entry_bytes <= @max_bytes
              @evict_cursor = (s + 1) & (SHARD_COUNT - 1)
              break
            end
            i += 1
          end
          break unless evicted_any
        end
      end
      stored = true
      shard_over = false
      @mutexes[shard].synchronize do
        b = @shards[shard]
        if unless_exist
          cur = b[key]
          if !cur.nil? && !expired?(cur)
            stored = false
          elsif cur
            b.delete(key)
            @shard_bytes[shard] = [@shard_bytes[shard] - cur[3].to_i, 0].max
          end
        elsif (old = b.delete(key))
          @shard_bytes[shard] = [@shard_bytes[shard] - old[3].to_i, 0].max
        end
        if stored
          if b.size >= MAX_ENTRIES_PER_SHARD
            now = monotonic_now
            b.delete_if do |_k, v|
              if !v[1].nil? && now >= v[1]
                @shard_bytes[shard] -= v[3].to_i
                true
              else
                false
              end
            end
            while b.size >= MAX_ENTRIES_PER_SHARD
              _ek, ev = b.shift
              @shard_bytes[shard] -= ev[3].to_i
            end
            @shard_bytes[shard] = 0 if @shard_bytes[shard] < 0
          end
          b[key] = [encoded, expires_at, version, entry_bytes]
          @shard_bytes[shard] += entry_bytes
        end
        shard_over = @shard_bytes[shard] > @max_bytes_per_shard
      end
      refresh_oversized_active_locked unless shard_over
      stored
    end
    private :admit_coordinated_locked

    def refresh_oversized_active_locked
      any_over = false
      s = 0
      while s < SHARD_COUNT
        @mutexes[s].synchronize do
          any_over = true if @shard_bytes[s] > @max_bytes_per_shard
        end
        break if any_over
        s += 1
      end
      @oversized_active = any_over
    end
    private :refresh_oversized_active_locked

    def delete(key, opts = nil)
      delete_entry(entry_key(key, opts))
    end

    def delete_multi(names, opts = nil)
      names.count { |name| delete(name, opts) }
    end

    # `/^a/` is the start of the name, not of the namespace before it.
    def delete_matched(matcher, opts = nil)
      prefix = entry_key("", opts)
      @shards.each do |bucket|
        bucket.keys.each { |k| delete_entry(k) if k.start_with?(prefix) && k.delete_prefix(prefix).match?(matcher) }
      end
      nil
    end

    def cleanup(_opts = nil)
      @shards.each_with_index do |bucket, s|
        bucket.keys.each { |k| live_encoded_after_expiry_recheck(s, k) }
      end
      nil
    end

    def exist?(key, opts = nil)
      !live_encoded(entry_key(key, opts), entry_version(key, opts)).nil?
    end

    # Rails' `ActiveSupport::Cache::Store#read_multi(*names)`: returns a Hash
    # mapping only the requested keys that are present (and unexpired) in the
    # store to their decoded values.
    def read_multi(*names)
      opts = names.last.instance_of?(Hash) ? names.pop : nil
      out = {}
      names.each do |name|
        encoded = live_encoded(entry_key(name, opts), entry_version(name, opts))
        out[name] = decode(encoded) unless encoded.nil?
      end
      out
    end

    # Rails' `ActiveSupport::Cache::Store#write_multi(hash, options = nil)`.
    def write_multi(hash, opts = nil)
      hash.each { |name, value| write(name, value, opts) }
      true
    end

    # Rails' `ActiveSupport::Cache::Store#fetch_multi(*names, **options, &block)`.
    def fetch_multi(*names, **opts)
      raise ArgumentError, "Missing block: `Cache#fetch_multi` requires a block." unless block_given?
      found = opts[:force] ? {} : read_multi(*names, opts)
      out = {}
      names.each do |name|
        if found.key?(name)
          out[name] = found[name]
        else
          value = yield(name)
          write(name, value, opts) unless value.nil? && opts[:skip_nil]
          out[name] = value
        end
      end
      out
    end

    def clear
      @oversized_mutex.synchronize do
        s = 0
        while s < SHARD_COUNT
          @mutexes[s].synchronize do
            @shards[s].clear
            @shard_bytes[s] = 0
          end
          s += 1
        end
        @oversized_active = false
      end
    end

    private

    # The name an entry is filed under. A String is nearly every one, and the fragment seam's own.
    def entry_key(key, opts)
      name = key.is_a?(String) ? key.to_s : ActiveSupport::Cache.expanded_key(key)
      namespace = opts.nil? ? nil : opts[:namespace]
      return name if namespace.nil?
      namespace = namespace.call if namespace.respond_to?(:call)
      "#{namespace}:#{name}"
    end

    # An entry of another version is a miss: a record's `cache_key` has no time in it.
    def entry_version(key, opts)
      given = opts.nil? ? nil : opts[:version]
      return given.to_s unless given.nil?
      return nil if key.is_a?(String) || key.is_a?(Symbol)
      expanded_version(key)
    end

    def expanded_version(key)
      return key.cache_version&.to_s if key.respond_to?(:cache_version)
      return nil unless key.is_a?(Array)
      versions = key.filter_map { |element| expanded_version(element) }
      versions.empty? ? nil : versions.join("/")
    end

    def live_encoded(k, version)
      s = shard_of(k)
      entry = @shards[s][k]
      return nil if entry.nil?
      return nil if version && entry[2] && version != entry[2]
      expired?(entry) ? live_encoded_after_expiry_recheck(s, k, version) : entry[0]
    end

    def delete_entry(k)
      s = shard_of(k)
      @mutexes[s].synchronize do
        removed = @shards[s].delete(k)
        return false if removed.nil?
        @shard_bytes[s] = [@shard_bytes[s] - removed[3].to_i, 0].max
        true
      end
    end

    # Hash all key bytes via Ruby's native `String#hash` so structured keys with
    # shared prefixes AND shared suffixes (e.g. trailing `/` or common timestamps)
    # distribute uniformly across all 32 shards instead of piling onto one shard
    # and tripping its per-shard byte budget.
    def shard_of(k)
      k.hash & (SHARD_COUNT - 1)
    end

    # Unlocked path already saw expiry. Re-check under the shard lock so
    # a write that landed in between is returned, not discarded as a miss.
    def live_encoded_after_expiry_recheck(s, k, version = nil)
      encoded = nil
      @mutexes[s].synchronize do
        entry = @shards[s][k]
        if entry && expired?(entry)
          @shards[s].delete(k)
          @shard_bytes[s] = [@shard_bytes[s] - entry[3].to_i, 0].max
        elsif entry && !(version && entry[2] && version != entry[2])
          encoded = entry[0]
        end
      end
      encoded
    end

    FAST_PATH_MAX_NODES = 2_000_000

    # Entry = [encoded_value, expires_at_or_nil, version_or_nil, estimated_bytes].
    # - Plain String / SafeString: frozen copy (shared zero-copy by `read_str`,
    #   dup'd by `read`, preserving `SafeString#html_safe?` without Marshal).
    # - ImmutableBox: deeply frozen/primitive value (including plain Data)
    #   returned zero-copy.
    # - CopyBox: acyclic plain Ruby graph (Array/Hash/String/Time/Date, plus
    #   plain Data holding a large deeply immutable subtree) copied on
    #   write and on read (preserving DAG identity and sharing immutable
    #   subtrees zero-copy).
    # - 1-elem Array: Marshal'd payload for mutable Data without frozen
    #   subtrees, Struct, records, custom classes, a mutable SafeString inside
    #   a graph, ivar-bearing objects, cycles, and oversized graphs.
    def encode(value)
      if value.nil? || value.equal?(true) || value.equal?(false) ||
         value.instance_of?(Float) || value.instance_of?(Symbol)
        return ImmutableBox.new(value, 8)
      end
      if value.instance_of?(Integer)
        return ImmutableBox.new(value, value.size)
      end
      if value.instance_of?(String)
        if value.instance_variables.empty? && value.singleton_methods.empty?
          return value.frozen? ? value : value.dup.freeze
        end
      elsif plain_safe_string?(value)
        return value if value.frozen?
        copy = ::SafeString.new(::String.new(value))
        copy.instance_variable_set(:@html_safe, false) unless value.html_safe?
        return copy.freeze
      elsif value.instance_of?(Time)
        if plain_time?(value)
          return ImmutableBox.new(value, 64) if value.frozen?
          copy = value.dup
          if defined?(ActiveSupport::RH_TIME_ZONES) &&
             (!value.utc? || ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count).to_i > 0)
            rz = ActiveSupport::RH_TIME_ZONES[value]
            if !rz.nil?
              ActiveSupport.respond_to?(:_rh_tag_time_zone) ? ActiveSupport._rh_tag_time_zone(copy, rz) : (ActiveSupport::RH_TIME_ZONES[copy] = rz)
            end
          end
          return CopyBox.new(copy, nil, 64)
        end
      elsif defined?(Date) && value.instance_of?(Date)
        if value.instance_variables.empty? && value.singleton_methods.empty?
          return value.frozen? ? ImmutableBox.new(value, 64) : CopyBox.new(value.dup, nil, 64)
        end
      elsif value.instance_of?(Array) || value.instance_of?(Hash) || plain_data?(value)
        states = {}.compare_by_identity
        bytes_acc = [0]
        state = classify_plain_graph(value, 0, {}.compare_by_identity, states, [FAST_PATH_MAX_NODES], bytes_acc)
        return ImmutableBox.new(value, bytes_acc[0]) if state == 2
        if state == 1
          if states.value?(2)
            used_imm = {}.compare_by_identity
            copied = deep_copy_plain(value, {}.compare_by_identity, states, used_imm)
            return CopyBox.new(copied, used_imm.empty? ? nil : used_imm, bytes_acc[0])
          elsif !plain_data?(value)
            copied = deep_copy_plain(value, {}.compare_by_identity)
            return CopyBox.new(copied, nil, bytes_acc[0])
          end
        end
      end
      [Marshal.dump(value)]
    end

    def decode(encoded)
      if encoded.is_a?(ImmutableBox)
        encoded.value
      elsif encoded.is_a?(CopyBox)
        deep_copy_plain(encoded.value, {}.compare_by_identity, encoded.immutable_nodes)
      elsif encoded.is_a?(Array)
        Marshal.load(encoded[0])
      else
        encoded.dup
      end
    end

    def estimate_entry_bytes(key, encoded)
      base = 64 + key.bytesize
      if encoded.is_a?(String)
        base + 40 + encoded.bytesize
      elsif encoded.is_a?(Array)
        base + 40 + encoded[0].bytesize
      elsif encoded.is_a?(ImmutableBox) || encoded.is_a?(CopyBox)
        base + encoded.bytes
      else
        base + 64
      end
    end

    def plain_time?(val)
      return false unless val.instance_variables.empty? && val.singleton_methods.empty?
      z = val.zone
      z.nil? || (z.instance_of?(String) && z.instance_variables.empty?)
    end

    def plain_safe_string?(val)
      return false unless defined?(::SafeString) && val.instance_of?(::SafeString)
      ivars = val.instance_variables
      (ivars.empty? || (ivars.length == 1 && ivars[0] == :@html_safe)) &&
        val.singleton_methods.empty?
    end

    def plain_data?(val)
      return false unless DATA_DECONSTRUCT && KERNEL_IS_A.bind_call(val, ::Data)
      return false unless KERNEL_FROZEN.bind_call(val)
      klass = KERNEL_CLASS.bind_call(val)
      !klass.name.nil? &&
        KERNEL_IVARS.bind_call(val).empty? &&
        KERNEL_SINGLETON_METHODS.bind_call(val).empty? &&
        !KERNEL_RESPOND_TO.bind_call(val, :marshal_dump, true) &&
        !KERNEL_RESPOND_TO.bind_call(val, :_dump, true) &&
        klass.instance_method(:deconstruct).owner == ::Data
    rescue NameError
      false
    end

    def plain_data_reconstructible?(klass)
      return false unless klass.instance_method(:initialize).owner == ::Data
      return false unless klass.respond_to?(:new)
      m = klass.method(:new)
      raw_loc = m.respond_to?(:__rubun_orig_source_location) ? m.__rubun_orig_source_location : m.source_location
      m.original_name == :new &&
        raw_loc.nil? &&
        m.owner == klass.singleton_class &&
        m.parameters == DATA_NEW_PARAMS
    rescue NameError
      false
    end

    # Single-pass graph classifier and exact byte estimator:
    # - 2: deeply immutable plain graph (returned zero-copy via ImmutableBox or
    #      skipped inside CopyBox reads)
    # - 1: acyclic plain graph containing at least one mutable node (CopyBox)
    # - 0: cyclic, mutable Data without frozen subtrees, Struct, custom/ivar-bearing, holding a mutable SafeString, too deep, or over node budget (Marshal)
    def classify_plain_graph(val, depth, visiting, states, budget, bytes_acc = nil)
      if val.nil? || val.equal?(true) || val.equal?(false) ||
         val.instance_of?(Float) || val.instance_of?(Symbol)
        bytes_acc[0] += 8 if bytes_acc && depth == 0
        return 2
      end
      if val.instance_of?(Integer)
        if bytes_acc
          sz = val.size
          bytes_acc[0] += sz if depth == 0 || sz > 8
        end
        return 2
      end
      if val.instance_of?(String)
        cached = states[val]
        return cached == 4 ? 2 : 1 unless cached.nil?
        budget[0] -= 1
        return 0 if budget[0] < 0
        return 0 unless val.instance_variables.empty? && val.singleton_methods.empty?
        if bytes_acc
          bs = val.bytesize
          bytes_acc[0] += (bs <= 23 ? 40 : 40 + bs)
        end
        if val.frozen?
          states[val] = 4
          return 2
        end
        states[val] = 3
        return 1
      end
      if defined?(Date) && val.instance_of?(Date)
        cached = states[val]
        return cached == 4 ? 2 : 1 unless cached.nil?
        budget[0] -= 1
        return 0 if budget[0] < 0
        return 0 unless val.instance_variables.empty? && val.singleton_methods.empty?
        bytes_acc[0] += 64 if bytes_acc
        if val.frozen?
          states[val] = 4
          return 2
        end
        states[val] = 3
        return 1
      end
      if plain_safe_string?(val)
        cached = states[val]
        return 2 unless cached.nil?
        budget[0] -= 1
        # Not a copy made here for a mutable one: Marshal reads a list of 40 a quarter faster, and writes it in half the time.
        return 0 if budget[0] < 0 || !val.frozen?
        if bytes_acc
          bs = val.bytesize
          bytes_acc[0] += (bs <= 23 ? 40 : 40 + bs)
        end
        states[val] = 4
        return 2
      end
      if val.instance_of?(Time)
        cached = states[val]
        return cached == 4 ? 2 : 1 unless cached.nil?
        budget[0] -= 1
        return 0 if budget[0] < 0
        return 0 unless plain_time?(val)
        bytes_acc[0] += 64 if bytes_acc
        if val.frozen?
          states[val] = 4
          return 2
        end
        states[val] = 3
        return 1
      end
      return 0 if depth >= FAST_PATH_MAX_DEPTH
      return 0 if visiting.key?(val)
      cached = states[val]
      return cached unless cached.nil?
      budget[0] -= 1
      return 0 if budget[0] < 0
      if val.instance_of?(Array)
        return 0 unless val.instance_variables.empty? && val.singleton_methods.empty?
        visiting[val] = true
        all_imm = val.frozen?
        i = 0
        n = val.length
        bytes_acc[0] += (n <= 3 ? 40 : 40 + n * 8) if bytes_acc
        while i < n
          st = classify_plain_graph(val[i], depth + 1, visiting, states, budget, bytes_acc)
          if st == 0
            visiting.delete(val)
            return 0
          end
          all_imm = false if st != 2
          i += 1
        end
        visiting.delete(val)
        state = all_imm ? 2 : 1
        states[val] = state
        return state
      end
      if val.instance_of?(Hash)
        return 0 if val.compare_by_identity? || !val.default_proc.nil? ||
                    !val.instance_variables.empty? || !val.singleton_methods.empty?
        visiting[val] = true
        all_imm = val.frozen?
        bytes_acc[0] += 168 + val.size * 32 if bytes_acc
        st_def = classify_plain_graph(val.default, depth + 1, visiting, states, budget, bytes_acc)
        if st_def == 0
          visiting.delete(val)
          return 0
        end
        all_imm = false if st_def != 2
        val.each do |k, v|
          sk = classify_plain_graph(k, depth + 1, visiting, states, budget, bytes_acc)
          if sk == 0
            visiting.delete(val)
            return 0
          end
          sv = classify_plain_graph(v, depth + 1, visiting, states, budget, bytes_acc)
          if sv == 0
            visiting.delete(val)
            return 0
          end
          all_imm = false if sk != 2 || sv != 2
        end
        visiting.delete(val)
        state = all_imm ? 2 : 1
        states[val] = state
        return state
      end
      if plain_data?(val)
        visiting[val] = true
        fields = DATA_DECONSTRUCT.bind_call(val)
        all_imm = true
        shared_nodes = 0
        i = 0
        n = fields.length
        bytes_acc[0] += (n <= 3 ? 40 : 40 + n * 8) if bytes_acc
        while i < n
          f = fields[i]
          left = budget[0]
          st = classify_plain_graph(f, depth + 1, visiting, states, budget, bytes_acc)
          if st == 0
            visiting.delete(val)
            return 0
          end
          shared_nodes += left - budget[0] if st == 2
          all_imm = false if st != 2
          i += 1
        end
        visiting.delete(val)
        if all_imm
          states[val] = 2
          return 2
        end
        klass = KERNEL_CLASS.bind_call(val)
        if shared_nodes >= MIN_SHARED_NODES && plain_data_reconstructible?(klass)
          states[val] = 1
          return 1
        end
        return 0
      end
      0
    end

    def deep_copy_plain(val, memo, immutable_nodes = nil, collect_imm = nil)
      return val if val.nil? || val.equal?(true) || val.equal?(false) ||
                    val.instance_of?(Integer) || val.instance_of?(Float) || val.instance_of?(Symbol)
      if immutable_nodes && immutable_nodes[val] == 2
        collect_imm[val] = 2 if collect_imm
        return val
      end
      return memo[val] if memo.key?(val)
      if val.instance_of?(Time)
        copy = val.frozen? ? val : val.dup
        if !copy.equal?(val) && defined?(ActiveSupport::RH_TIME_ZONES) &&
           (!val.utc? || ActiveSupport.instance_variable_get(:@__rh_utc_alias_tz_count).to_i > 0)
          rz = ActiveSupport::RH_TIME_ZONES[val]
          if !rz.nil?
            ActiveSupport.respond_to?(:_rh_tag_time_zone) ? ActiveSupport._rh_tag_time_zone(copy, rz) : (ActiveSupport::RH_TIME_ZONES[copy] = rz)
          end
        end
        memo[val] = copy
        return copy
      end
      if val.instance_of?(String) || (defined?(::SafeString) && val.instance_of?(::SafeString)) ||
         (defined?(Date) && val.instance_of?(Date))
        copy = val.frozen? ? val : val.dup
        memo[val] = copy
        return copy
      end
      if val.instance_of?(Array)
        out = Array.new(val.length)
        memo[val] = out
        i = 0
        n = val.length
        while i < n
          out[i] = deep_copy_plain(val[i], memo, immutable_nodes, collect_imm)
          i += 1
        end
        return val.frozen? ? out.freeze : out
      end
      if val.instance_of?(Hash)
        out = val.default.nil? ? {} : Hash.new(deep_copy_plain(val.default, memo, immutable_nodes, collect_imm))
        memo[val] = out
        val.each { |k, v| out[deep_copy_plain(k, memo, immutable_nodes, collect_imm)] = deep_copy_plain(v, memo, immutable_nodes, collect_imm) }
        return val.frozen? ? out.freeze : out
      end
      if DATA_DECONSTRUCT && KERNEL_IS_A.bind_call(val, ::Data)
        klass = KERNEL_CLASS.bind_call(val)
        fields = DATA_DECONSTRUCT_KEYS.bind_call(val, nil)
        copied = {}
        fields.each { |k, v| copied[k] = deep_copy_plain(v, memo, immutable_nodes, collect_imm) }
        out = CLASS_ALLOCATE.bind_call(klass)
        DATA_INITIALIZE.bind_call(out, **copied)
        KERNEL_FREEZE.bind_call(out) unless KERNEL_FROZEN.bind_call(out)
        memo[val] = out
        return out
      end
      val
    end

    def expired?(entry)
      at = entry[1]
      !at.nil? && monotonic_now >= at
    end

    # Match Rails' `ActiveSupport::Cache::MemoryStore` (`Time.now.to_f`) so
    # test time helpers (`travel`, `travel_to`) expire cached entries.
    def monotonic_now
      Time.now.to_f
    end
  end
end

# CRuby overlay extensions for `ActiveSupport::Cache`:
# 1. Allow `MemoryStore.copy_within` to safely duplicate arbitrary marshalable
#    Ruby objects (e.g. `Time`, `Date`, `Data`, `Struct`, records) while still
#    rejecting cycles, identity hashes, and default-proc hashes.
# 2. Provide `ActiveSupport::Cache::FileStore` with Rails-compatible file-based
#    expiry (`Time.now`) and `unless_exist:` behavior.
require "digest"
require "fileutils"

module ActiveSupport
  module Cache
    if defined?(ActiveSupport::Cache::MemoryStore)
      class MemoryStore
        class << self
          alias_method :_rh_shared_copy_within, :copy_within

          def copy_within(value, ancestors)
            return value.dup if value.is_a?(String)
            if value.instance_of?(Array)
              raise ArgumentError, "MemoryStore cannot safely copy a recursive value" if ancestors.any? { |ancestor| ancestor.equal?(value) }
              ancestors << value
              out = value.map { |item| MemoryStore.copy_within(item, ancestors) }
              ancestors.pop
              return out
            end
            if value.instance_of?(Hash)
              raise ArgumentError, "MemoryStore cannot safely copy a recursive value" if ancestors.any? { |ancestor| ancestor.equal?(value) }
              raise ArgumentError, "MemoryStore cannot safely copy an identity Hash" if value.compare_by_identity?
              raise ArgumentError, "MemoryStore cannot safely copy a Hash with a default proc" if value.default_proc
              ancestors << value
              out = Hash.new(MemoryStore.copy_within(value.default, ancestors))
              value.each do |key, item|
                out[MemoryStore.copy_within(key, ancestors)] = MemoryStore.copy_within(item, ancestors)
              end
              ancestors.pop
              return out
            end
            return value if value.nil? || value.equal?(true) || value.equal?(false)
            return value if value.instance_of?(Integer) || value.instance_of?(Float) || value.instance_of?(Symbol)
            return value if value.frozen? && !value.is_a?(Array) && !value.is_a?(Hash)
            begin
              Marshal.load(Marshal.dump(value))
            rescue TypeError
              value.dup
            end
          end
        end
      end
    end

    unless defined?(ActiveSupport::Cache::FileStore)
      class FileStore
        attr_reader :cache_path

        def initialize(cache_path, options = nil)
          @cache_path = cache_path.to_s
          @options = options.is_a?(Hash) ? options : {}
          FileUtils.mkdir_p(@cache_path)
        end

        def read(name, options = nil)
          entry = read_entry(entry_path(name))
          entry.nil? ? nil : entry[:value]
        end

        def write(name, value, options = nil)
          opts = options.is_a?(Hash) ? options : {}
          path = entry_path(name)
          ttl = opts[:expires_in] || opts["expires_in"]
          expires_at = ttl ? (Time.now.to_f + ttl.to_f) : nil
          if opts[:unless_exist] || opts["unless_exist"]
            FileUtils.mkdir_p(File.dirname(path))
            data = Marshal.dump({ value: value, expires_at: expires_at })
            # Mirrors Rails' FileStore `unless_exist:` check: if a cache file is
            # still present on disk (even expired, until read/deleted), the
            # exclusive write refuses and returns false.
            begin
              File.open(path, File::WRONLY | File::CREAT | File::EXCL | File::BINARY) do |f|
                f.write(data)
              end
              return true
            rescue Errno::EEXIST
              return false
            end
          end
          write_entry(path, value, expires_at)
        end

        def fetch(name, options = nil, &block)
          existing = read(name, options)
          return existing unless existing.nil?
          return nil unless block_given?
          val = yield
          write(name, val, options)
          val
        end

        def delete(name, _options = nil)
          delete_file(entry_path(name))
        end

        def exist?(name, options = nil)
          !read(name, options).nil?
        end

        def clear(_options = nil)
          return unless Dir.exist?(@cache_path)
          Dir.glob(File.join(@cache_path, "**", "*")).sort.reverse_each do |entry|
            if File.file?(entry)
              File.delete(entry) rescue nil
            elsif Dir.exist?(entry) && entry != @cache_path
              Dir.rmdir(entry) rescue nil
            end
          end
          nil
        end

        def read_str(key)
          val = read(key)
          val.is_a?(String) ? val : nil
        end

        def write_str(key, value, ttl)
          s = value.to_s
          write(key, s, ttl.to_i > 0 ? { expires_in: ttl.to_i } : {})
          s
        end

        def fetch_str(key, ttl, &block)
          fetch(key, ttl.to_i > 0 ? { expires_in: ttl.to_i } : {}, &block)
        end

        def increment(name, amount = 1, options = nil)
          path = entry_path(name)
          entry = read_entry(path)
          if entry
            cur = entry[:value].to_i + amount.to_i
            write_entry(path, cur, entry[:expires_at])
          else
            opts = options.is_a?(Hash) ? options : {}
            ttl = opts[:expires_in] || opts["expires_in"]
            expires_at = ttl ? (Time.now.to_f + ttl.to_f) : nil
            cur = amount.to_i
            write_entry(path, cur, expires_at)
          end
          cur
        end

        def decrement(name, amount = 1, options = nil)
          increment(name, -amount.to_i, options)
        end

        def increment_str(key, amount, ttl)
          increment(key, amount, ttl.to_i > 0 ? { expires_in: ttl.to_i } : {})
        end

        private

        def read_entry(path)
          return nil unless File.file?(path)
          raw = File.binread(path)
          payload = Marshal.load(raw)
          expires_at = payload[:expires_at]
          if !expires_at.nil? && Time.now.to_f >= expires_at
            delete_file(path)
            return nil
          end
          payload
        rescue Errno::ENOENT, ArgumentError, TypeError
          nil
        end

        def write_entry(path, value, expires_at)
          FileUtils.mkdir_p(File.dirname(path))
          data = Marshal.dump({ value: value, expires_at: expires_at })
          tmp = "#{path}.#{Process.pid}.#{Thread.current.object_id}.tmp"
          begin
            File.binwrite(tmp, data)
            File.rename(tmp, path)
          ensure
            File.delete(tmp) if File.exist?(tmp)
          end
          true
        end

        def entry_path(name)
          digest = ::Digest::SHA256.hexdigest(name.to_s)
          File.join(@cache_path, digest[0, 2], digest[2, 2], digest)
        end

        def delete_file(path)
          File.delete(path)
          true
        rescue Errno::ENOENT
          false
        end
      end
    end
  end
end
