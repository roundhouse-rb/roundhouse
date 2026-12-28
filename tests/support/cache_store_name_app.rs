//! `ActiveSupport::Cache::Store` as a class to ask for: the app `emit_and_run::cache_store_name` and its Spinel lane share.
//! The expected line is Rails 8.1.4's, from the same class run under it.

use super::emit_and_run;

const PROBE: &str = r##"class StoreProbe
  def self.kind(value)
    case value
    when ActiveSupport::Cache::Store then "store"
    when nil then "nil"
    else "other"
    end
  end

  def self.store?(value) = value.is_a?(ActiveSupport::Cache::Store)

  # @rbs (ActiveSupport::Cache::Store store) -> untyped
  def self.warm(store)
    store.write("k", "v")
    [store.read("k"), store.fetch("j") { "made" }, store.exist?("nope")]
  end

  def self.pick(store = nil)
    raise ArgumentError, "no store" unless store.nil? || store.is_a?(ActiveSupport::Cache::Store)
    store || Rails.cache
  end

  def self.run
    mem = ActiveSupport::Cache::MemoryStore.new
    none = ActiveSupport::Cache::NullStore.new
    out = [mem, none, Rails.cache, "x", 1, nil].map { |v| kind(v) }
    out << store?(mem) << store?(none) << store?(Rails.cache) << store?("x") << store?({})
    out << (ActiveSupport::Cache::Store === mem)
    out << warm(mem) << warm(none)
    out << pick(mem).equal?(mem) << kind(pick)
    out.inspect
  end
end
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog()
        .write("app/services/store_probe.rb", PROBE)
        .write("sig/store_probe.rbs", "class StoreProbe\n  def self.warm: (ActiveSupport::Cache::Store store) -> untyped\nend\n")
}

pub const SCRIPT: &str = "puts StoreProbe.run\n";

pub const RAILS_LINE: &str = r##"["store", "store", "store", "other", "other", "nil", true, true, true, false, false, true, ["v", "made", false], [nil, "made", false], true, "store"]"##;
