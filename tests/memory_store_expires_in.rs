//! `ActiveSupport::Cache::MemoryStore` supports `expires_in:` and
//! `unless_exist:` entry options on `write` and `fetch`, while still
//! rejecting unsupported options fail-closed; and `Rails::Cache` in
//! `runtime/spinel/fragment_cache.rb` persists string writes and reads
//! with `expires_in:` and `unless_exist:`.

#[path = "support/emit_and_run.rs"]
mod emit_and_run;

use std::path::Path;
use std::process::Command;

#[test]
fn memory_store_supports_expires_in_and_unless_exist() {
    let run = emit_and_run::empty_app().run_ruby(
        r#"store = ActiveSupport::Cache::MemoryStore.new

# Plain write with positive expires_in (Integer & Float) and ActiveSupport::Duration.
raise "write int" unless store.write("tabs", [{ "id" => 0, "title" => "Aba 1" }], expires_in: 60) == true
raise "read tabs" unless store.read("tabs") == [{ "id" => 0, "title" => "Aba 1" }]
raise "write dur" unless store.write("rows", "[{\"a\":1}]", expires_in: ActiveSupport::Duration.seconds(15)) == true
raise "read rows" unless store.read("rows") == "[{\"a\":1}]"

# Expiring entry actually expires after its TTL.
store.write("short", "gone-soon", expires_in: 0.05)
raise "short before" unless store.read("short") == "gone-soon" && store.exist?("short")
sleep 0.08
raise "short after read" unless store.read("short").nil?
raise "short after exist?" if store.exist?("short")

# expires_in: 0 expires immediately and clears any previous value.
store.write("zero", "old")
store.write("zero", "new", expires_in: 0)
raise "zero cleared" unless store.read("zero").nil?

# unless_exist: true preserves an existing live entry, succeeds after expiry.
raise "ue first" unless store.write("lock", "a", unless_exist: true, expires_in: 0.05) == true
raise "ue second" unless store.write("lock", "b", unless_exist: true, expires_in: 60) == false
raise "ue kept" unless store.read("lock") == "a"
sleep 0.08
raise "ue after expiry" unless store.write("lock", "c", unless_exist: true, expires_in: 60) == true
raise "ue updated" unless store.read("lock") == "c"

# fetch with expires_in caches the computed value and recomputes after expiry.
calls = 0
v1 = store.fetch("f", expires_in: 0.05) { calls += 1; "v#{calls}" }
v2 = store.fetch("f", expires_in: 0.05) { calls += 1; "v#{calls}" }
sleep 0.08
v3 = store.fetch("f", expires_in: 0.05) { calls += 1; "v#{calls}" }
raise "fetch ttl" unless [v1, v2, v3] == ["v1", "v1", "v2"]

# Unsupported options still fail closed with ArgumentError.
rejected_write = begin
  store.write("bad", "x", namespace: "ns")
  false
rescue ArgumentError
  true
end
rejected_read = begin
  store.read("tabs", namespace: "ns")
  false
rescue ArgumentError
  true
end
raise "reject bad opts" unless rejected_write && rejected_read

puts "OK"
"#,
    );
    run.assert_passes();
    assert_eq!(run.stdout, "OK\n", "stderr:\n{}", run.stderr);
}

#[test]
fn spinel_fragment_cache_reads_and_writes_string_entries_with_ttl_and_unless_exist() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = r#"
require "base64"
require "json"
require_relative "runtime/ruby/rails"
require_relative "runtime/spinel/fragment_cache"
require_relative "runtime/spinel/active_support_duration"

cache = Rails::Cache.new
cache.clear

raise "initial miss" unless cache.read("sheets/ver/1").nil?
raise "write str" unless cache.write("sheets/ver/1", "abc123", expires_in: 60) == true
raise "read str" unless cache.read("sheets/ver/1") == "abc123"
raise "exist?" unless cache.exist?("sheets/ver/1")

raise "write zero clears" unless cache.write("sheets/ver/1", "x", expires_in: 0) == true
raise "after zero" unless cache.read("sheets/ver/1").nil?

raise "lock acquire" unless cache.write("sheets/lock/1", true, unless_exist: true, expires_in: 60) == true
raise "lock busy" unless cache.write("sheets/lock/1", true, unless_exist: true, expires_in: 60) == false
cache.delete("sheets/lock/1")
raise "lock reacquire" unless cache.write("sheets/lock/1", true, unless_exist: true, expires_in: 60) == true

puts "OK"
"#;
    let out = Command::new("ruby")
        .current_dir(root)
        .args(["-e", script])
        .output()
        .expect("run ruby");
    assert!(
        out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "OK\n");
}
