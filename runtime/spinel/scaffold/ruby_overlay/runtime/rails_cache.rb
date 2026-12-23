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

    def initialize
      @shards = []
      @mutexes = []
      i = 0
      while i < SHARD_COUNT
        @shards.push({})
        @mutexes.push(Mutex.new)
        i += 1
      end
    end

    def fetch(key, opts = {})
      k = key.to_s
      s = shard_of(k)
      entry = @shards[s][k]
      return decode(entry[0]) if entry && !expired?(entry)
      value = yield
      write(key, value, opts)
      value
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
      @mutexes[shard].synchronize do
        store_in_shard(@shards[shard], k, [s_val, expires_at])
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
      @mutexes[s].synchronize do
        entry = @shards[s][k]
        if entry && !expired?(entry) && entry[0].is_a?(String)
          n = entry[0].to_i + amount
          @shards[s][k] = [n.to_s.freeze, entry[1]]
          n
        else
          store_in_shard(@shards[s], k, [amount.to_s.freeze, ttl.to_i > 0 ? monotonic_now + ttl.to_i : nil])
          amount
        end
      end
    end

    # Rails' `increment(name, amount = 1, expires_in:)`, the call
    # `rate_limit` makes on the controller's `cache_store`.
    def increment(key, amount = 1, expires_in: 0)
      increment_str(key, amount, expires_in.to_i)
    end

    def read(key, opts = {})
      k = key.to_s
      s = shard_of(k)
      entry = @shards[s][k]
      return nil if entry.nil?
      encoded = expired?(entry) ? live_encoded_after_expiry_recheck(s, k) : entry[0]
      encoded.nil? ? nil : decode(encoded)
    end

    def write(key, value, opts = {})
      expires_at = nil
      ttl = opts[:expires_in]
      expires_at = monotonic_now + ttl.to_f if ttl
      # Freeze the stored String so `read_str` can hand it back without
      # a copy. `read` still dups (decode), so an untyped caller that
      # mutates what it fetched cannot corrupt the store — the same
      # contract `write_str` already keeps.
      encoded = value.is_a?(String) ? value.dup.freeze : [Marshal.dump(value)]
      k = key.to_s
      s = shard_of(k)
      if opts[:unless_exist]
        stored = false
        @mutexes[s].synchronize do
          entry = @shards[s][k]
          if entry.nil? || expired?(entry)
            store_in_shard(@shards[s], k, [encoded, expires_at])
            stored = true
          end
        end
        return stored
      end
      @mutexes[s].synchronize { store_in_shard(@shards[s], k, [encoded, expires_at]) }
      value
    end

    def store_in_shard(bucket, key, entry)
      if !bucket.key?(key) && bucket.size >= MAX_ENTRIES_PER_SHARD
        now = monotonic_now
        bucket.delete_if { |_k, v| !v[1].nil? && now >= v[1] }
        bucket.shift while bucket.size >= MAX_ENTRIES_PER_SHARD
      end
      bucket[key] = entry
    end
    private :store_in_shard

    def delete(key, opts = {})
      k = key.to_s
      s = shard_of(k)
      @mutexes[s].synchronize { @shards[s].delete(k) }
      nil
    end

    def exist?(key, opts = {})
      k = key.to_s
      s = shard_of(k)
      entry = @shards[s][k]
      return false if entry.nil?
      return true unless expired?(entry)
      !live_encoded_after_expiry_recheck(s, k).nil?
    end

    # Rails' `ActiveSupport::Cache::Store#read_multi(*names)`: returns a Hash
    # mapping only the requested keys that are present (and unexpired) in the
    # store to their decoded values.
    def read_multi(*names)
      out = {}
      names.each do |name|
        k = name.to_s
        s = shard_of(k)
        entry = @shards[s][k]
        next if entry.nil?
        encoded = expired?(entry) ? live_encoded_after_expiry_recheck(s, k) : entry[0]
        out[name] = decode(encoded) unless encoded.nil?
      end
      out
    end

    # Rails' `ActiveSupport::Cache::Store#write_multi(hash, options = nil)`.
    def write_multi(hash, opts = {})
      hash.each { |name, value| write(name, value, opts) }
      true
    end

    # Rails' `ActiveSupport::Cache::Store#fetch_multi(*names, **options, &block)`.
    def fetch_multi(*names, **opts)
      found = read_multi(*names)
      out = {}
      names.each do |name|
        if found.key?(name)
          out[name] = found[name]
        else
          value = yield(name)
          write(name, value, opts)
          out[name] = value
        end
      end
      out
    end

    def clear
      s = 0
      while s < SHARD_COUNT
        @mutexes[s].synchronize { @shards[s].clear }
        s += 1
      end
    end

    private

    # Same tail-byte mix as Spinel's `Rails::Cache#shard_of`: fragment
    # keys share a long `views/…` prefix and differ in the id/timestamp
    # at the end; hashing the head would pin a whole room on one shard.
    def shard_of(k)
      n = k.bytesize
      return 0 if n == 0
      ((k.getbyte(n - 1) * 31) + k.getbyte(n / 2)) % SHARD_COUNT
    end

    # Unlocked path already saw expiry. Re-check under the shard lock so
    # a write that landed in between is returned, not discarded as a miss.
    def live_encoded_after_expiry_recheck(s, k)
      encoded = nil
      @mutexes[s].synchronize do
        entry = @shards[s][k]
        if entry && expired?(entry)
          @shards[s].delete(k)
        elsif entry
          encoded = entry[0]
        end
      end
      encoded
    end

    # Entry = [encoded_value, expires_at_or_nil]; a Marshal'd payload is
    # boxed in a 1-elem Array so a cached String and a Marshal String
    # can't be confused.
    def decode(encoded)
      encoded.is_a?(Array) ? Marshal.load(encoded[0]) : encoded.dup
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
