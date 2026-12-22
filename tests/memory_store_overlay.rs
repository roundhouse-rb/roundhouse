//! CRuby overlay `Rails::MemoryStore` (shard / RCU / Marshal).

use std::path::Path;
use std::process::Command;

#[allow(dead_code)]
#[path = "support/prerequisite.rs"]
mod prerequisite;

#[test]
fn overlay_read_str_does_not_dup_a_cached_fragment() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/rails_cache"

store = Rails::MemoryStore.new
frag = "message-html" * 32
store.write_str("k", frag, 0)
hit = store.read_str("k")
raise "miss" if hit.nil?
raise "duped" unless hit.equal?(store.read_str("k"))
raise "mutated store" unless hit.frozen?
begin
  hit << "x"
  raise "frozen fragment was mutable"
rescue FrozenError
end
other = store.read("k")
raise "untyped read must still dup" if other.equal?(hit)
other << "x"
raise "store corrupted" unless store.read_str("k") == frag
# write (untyped) also freezes, so a later read_str cannot mutate
# the shared entry — CodeRabbit on #432.
store.write("k2", "plain")
hit2 = store.read_str("k2")
raise "write miss" if hit2.nil?
raise "write not frozen" unless hit2.frozen?
begin
  hit2 << "x"
  raise "write-path fragment was mutable"
rescue FrozenError
end
raise "write store corrupted" unless store.read_str("k2") == "plain"
puts "ALL OK"
"#;
    let Some(out) = prerequisite::output_of(Command::new("ruby").arg("-e").arg(script).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "overlay read_str failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

#[test]
fn overlay_memory_store_shards_match_spinel_and_survive_races() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // r## so Ruby `"#{…}"` interpolations do not terminate the raw string.
    let script = r##"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/rails_cache"

raise "shard count" unless Rails::MemoryStore::SHARD_COUNT == 32

# Runtime formula parity with Spinel is gated in runtime_files.rs
# (canonical mix substring). This driver checks the live method.
def expected_shard_of(k)
  n = k.bytesize
  return 0 if n == 0
  ((k.getbyte(n - 1) * 31) + k.getbyte(n / 2)) % 32
end

store = Rails::MemoryStore.new
[
  "",
  "a",
  "views/rooms/show/messages/1-20260101120000",
  "views/rooms/show/messages/99-20260101125959",
  "views/coll/" + ("x" * 200) + "/memberships/7-1",
].each do |k|
  a = store.send(:shard_of, k)
  b = expected_shard_of(k)
  raise "shard_of mismatch for #{k.inspect}: #{a} vs #{b}" unless a == b
end

# Marshal payloads still round-trip (boxed Array encoding, not a String).
payload = { "id" => 7, "tags" => ["a", "b"] }
store.write("marshal-k", payload)
got = store.read("marshal-k")
raise "marshal miss" if got.nil?
raise "marshal equal?" if got.equal?(payload)
raise "marshal body #{got.inspect}" unless got == payload
raise "read_str must miss marshal" unless store.read_str("marshal-k").nil?

# TTL: plant an already-expired timestamp rather than sleeping past
# a 1s window (50 ms of slack flakes on a loaded CI host).
store.write_str("ttl-k", "old", 1)
raise "ttl prime" unless store.read_str("ttl-k") == "old"
ttl_s = store.send(:shard_of, "ttl-k")
store.instance_variable_get(:@shards)[ttl_s]["ttl-k"] =
  ["old".freeze, Process.clock_gettime(Process::CLOCK_MONOTONIC) - 1]
raise "ttl still live" unless store.read_str("ttl-k").nil?

# Expired-eviction re-check: reader observes stale, blocks on the shard
# lock, a fresher entry is installed before the lock is released — must
# return the fresh String, not nil (the bug if delete's miss path always
# returned after the re-check).
k = "race-ttl"
s = store.send(:shard_of, k)
past = Process.clock_gettime(Process::CLOCK_MONOTONIC) - 10
shards = store.instance_variable_get(:@shards)
mutexes = store.instance_variable_get(:@mutexes)
shards[s][k] = ["stale".freeze, past]
held = Queue.new
release = Queue.new
results = Queue.new
locker = Thread.new do
  mutexes[s].synchronize do
    held << true
    release.pop
  end
end
held.pop
reader = Thread.new { results << store.read_str(k) }
deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + 2
Thread.pass until reader.status == "sleep" || !reader.alive? ||
  Process.clock_gettime(Process::CLOCK_MONOTONIC) > deadline
raise "reader never blocked on shard mutex (#{reader.status.inspect})" unless reader.status == "sleep"
shards[s][k] = ["fresh".freeze, nil]
release << true
locker.join
reader.join
got = results.pop
raise "recheck missed fresh: #{got.inspect}" unless got == "fresh"
raise "store lost fresh" unless store.read_str(k) == "fresh"

# Multi-thread Puma shape: many keys across shards, RMW increment, mixed
# read_str / write_str. No lost increments; every written key readable.
n_threads = 8
n_keys = 64
rounds = 40
errs = Queue.new
threads = n_threads.times.map do |t|
  Thread.new do
    begin
      rounds.times do |r|
        k = "views/rooms/show/messages/#{(t * rounds + r) % n_keys}-ts"
        store.write_str(k, "body-#{t}-#{r}", 0)
        hit = store.read_str(k)
        raise "lost write #{k}" if hit.nil? || !hit.start_with?("body-")
        store.increment_str("rate-#{t % 4}", 1, 60)
      end
    rescue => e
      errs << "#{e.class}: #{e.message}"
    end
  end
end
threads.each(&:join)
raise errs.pop unless errs.empty?
total = 4.times.sum { |i| store.read_str("rate-#{i}").to_i }
expected = n_threads * rounds
raise "increment lost: #{total} != #{expected}" unless total == expected

# Clear wipes every shard.
store.clear
raise "clear left str" unless store.read_str("views/rooms/show/messages/0-ts").nil?
raise "clear left rate" unless store.read_str("rate-0").nil?

puts "ALL OK"
"##;
    let Some(out) = prerequisite::output_of(Command::new("ruby").arg("-e").arg(script).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "overlay MemoryStore shard/race failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

#[test]
fn spinel_fragment_cache_write_unless_exist_distinguishes_explicit_expiry() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/ruby/rails"
require_relative "runtime/spinel/fragment_cache"

cache = Rails::Cache.new
cache.clear

now = 1_900_000_000.0
Time.singleton_class.alias_method :__fc_orig_now, :now
Time.define_singleton_method(:now) { Time.at(now) }

begin
  # Explicit expires_in: 0 does not store a permanent sentinel 0.0 entry.
  raise "zero acquire" unless cache.write("lock/zero", "1", unless_exist: true, expires_in: 0) == true
  raise "zero should expire" unless cache.read_str("lock/zero").nil?
  cache.write("lock/zero-live", "1")
  raise "zero over a live entry" unless cache.write("lock/zero-live", "2", unless_exist: true, expires_in: 0) == false
  raise "zero kept the live entry" unless cache.read_str("lock/zero-live") == "1"
  raise "zero reacquire" unless cache.write("lock/zero", "2", unless_exist: true, expires_in: 10) == true
  raise "zero live after reacquire" unless cache.read_str("lock/zero") == "2"

  # Fractional expires_in: 0.5 holds before 0.5s and expires at 0.5s.
  raise "frac acquire" unless cache.write("lock/frac", "1", unless_exist: true, expires_in: 0.5) == true
  now += 0.25
  raise "frac should block" unless cache.write("lock/frac", "2", unless_exist: true, expires_in: 0.5) == false
  raise "frac still readable" unless cache.read_str("lock/frac") == "1"
  now += 0.3
  raise "frac should expire" unless cache.read_str("lock/frac").nil?
  raise "frac reacquire" unless cache.write("lock/frac", "3", unless_exist: true, expires_in: 10) == true

  # Omitted expires_in stays permanent (no-expiry sentinel).
  raise "perm acquire" unless cache.write("lock/perm", "1", unless_exist: true) == true
  now += 100_000.0
  raise "perm should block" unless cache.write("lock/perm", "2", unless_exist: true) == false
  raise "perm still readable" unless cache.read_str("lock/perm") == "1"

  # Typed helper write_if_absent_str preserves documented ttl=0 permanent behavior.
  raise "typed acquire" unless cache.write_if_absent_str("lock/typed", "1", 0) == true
  now += 100_000.0
  raise "typed should block" unless cache.write_if_absent_str("lock/typed", "2", 0) == false
  raise "typed still readable" unless cache.read_str("lock/typed") == "1"
  # A full shard is emptied before the new key goes in, so the key just written is held.
  cache.clear
  full = []
  i = 0
  while full.length < Rails::Cache::SHARD_MAX
    k = "fill/#{i}"
    full << k if cache.shard_of(k) == cache.shard_of("lock/cap")
    i += 1
  end
  full.each { |k| cache.write_str(k, "v", 0) }
  raise "cap acquire" unless cache.write("lock/cap", "1", unless_exist: true) == true
  raise "cap entry dropped" unless cache.read_str("lock/cap") == "1"
  raise "cap reacquired" unless cache.write("lock/cap", "2", unless_exist: true) == false
  cache.clear
  full.each { |k| cache.write_str(k, "v", 0) }
  cache.write_str("lock/cap", "w", 0)
  raise "cap write dropped" unless cache.read_str("lock/cap") == "w"
ensure
  Time.singleton_class.alias_method :now, :__fc_orig_now
  Time.singleton_class.remove_method :__fc_orig_now
end

puts "ALL OK"
"##;
    let Some(out) = prerequisite::output_of(Command::new("ruby").arg("-e").arg(script).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "spinel fragment_cache unless_exist failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}

#[test]
fn overlay_memory_store_preserves_fractional_expires_in_for_unless_exist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r##"
require_relative "runtime/spinel/scaffold/ruby_overlay/runtime/rails_cache"

store = Rails::MemoryStore.new
now = 1000.0
store.define_singleton_method(:monotonic_now) { now }

# Sub-second expires_in: 0.5 holds until 0.5s elapses, then expires.
raise "frac acquire" unless store.write("lock/frac", "1", unless_exist: true, expires_in: 0.5) == true
now += 0.25
raise "frac should block" unless store.write("lock/frac", "2", unless_exist: true, expires_in: 0.5) == false
raise "frac still readable" unless store.read("lock/frac") == "1"
now += 0.25
raise "frac should expire at deadline" unless store.read("lock/frac").nil?
raise "frac reacquire" unless store.write("lock/frac", "3", unless_exist: true, expires_in: 10) == true
raise "frac updated" unless store.read("lock/frac") == "3"

# Explicit expires_in: 0 expires immediately.
store.write("lock/zero", "1", expires_in: 0)
raise "zero should expire" unless store.read("lock/zero").nil?
raise "zero reacquire" unless store.write("lock/zero", "2", unless_exist: true, expires_in: 10) == true

# Omitted expires_in stays permanent.
raise "perm acquire" unless store.write("lock/perm", "1", unless_exist: true) == true
now += 100_000.0
raise "perm should block" unless store.write("lock/perm", "2", unless_exist: true) == false
raise "perm still readable" unless store.read("lock/perm") == "1"

puts "ALL OK"
"##;
    let Some(out) = prerequisite::output_of(Command::new("ruby").arg("-e").arg(script).current_dir(root)) else {
        return;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("ALL OK"),
        "overlay fractional expires_in failed\n=== stdout ===\n{stdout}\n=== stderr ===\n{stderr}"
    );
    assert!(out.status.success(), "driver exited {:?}", out.status.code());
}
