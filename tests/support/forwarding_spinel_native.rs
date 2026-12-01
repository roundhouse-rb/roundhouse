//! Shared public Ruby fixtures for native keyword-splat / forwarding tests
//! exercised on CRuby, emitted Ruby, Spinel, and keyword-flattening targets.

pub const SOURCE: &str = r#"
class UnrelatedForwarder
  def call(...)
    :unrelated
  end
end

class ScopedService
  def self.call(**kw)
    new.call(**kw)
  end

  def call(a:, b: 2)
    [:svc, a, b]
  end
end

class DynamicInvoker
  def self.run(fn, opts)
    fn.call(**opts)
  end
end

class RelayTarget
  def target(x, a:, b: 10)
    [x, a, b]
  end

  def fwd(...)
    target(...)
  end

  def self.via_param(relay, kw)
    relay.fwd(1, **kw)
  end

  def self.direct(kw)
    new.fwd(2, **kw)
  end
end

class KeywordProxy
  def inner(a:, b: 2, **rest)
    [a, b, rest]
  end

  def outer(**)
    inner(**)
  end

  def self.via_receiver(target, **)
    target.inner(**)
  end
end
"#;

pub const ASSERTIONS: &str = r#"
opts = { a: 5 }
lam = ->(a:, b: 9) { [:proc, a, b] }
p ScopedService.call(**opts)
p DynamicInvoker.run(ScopedService.new, opts)
p DynamicInvoker.run(lam, opts)
p DynamicInvoker.run(UnrelatedForwarder.new, opts)

relay = RelayTarget.new
p RelayTarget.via_param(relay, { a: 3 })
p RelayTarget.via_param(relay, { a: 3, b: 4 })
p RelayTarget.direct({ a: 7 })

proxy = KeywordProxy.new
p proxy.outer(a: 3, extra: 4)
p KeywordProxy.via_receiver(proxy, a: 8, b: 9, tag: :ok)
"#;

/// `Data.define` subclass `initialize` calling `super(a:, b:, **rest)` or
/// `super(**kw)`. Admitted on Ruby/JRuby (CRuby semantics raise `ArgumentError`
/// on unknown keywords), kept refused on Spinel because Spinel accepts unknown
/// keywords through `super` into `Data#initialize`.
pub const DATA_SUPER_SOURCE: &str = r#"
BaseRecord = Data.define(:a, :b, :c)

class ChildRecord < BaseRecord
  def initialize(a:, b: 1, **rest)
    super(a:, b:, **rest)
  end
end

BlockRecord = Data.define(:a, :b, :c) do
  def initialize(a:, b: 1, **rest)
    super(a:, b:, **rest)
  end
end

ZBase = Data.define(:a, :b)

class ZSplat < ZBase
  def initialize(**kw)
    super(**kw)
  end
end
"#;

pub const DATA_SUPER_ASSERTIONS: &str = r#"
child_default = ChildRecord.new(a: 10, c: 30)
child_explicit = ChildRecord.new(a: 10, b: 20, c: 30)
block_default = BlockRecord.new(a: 11, c: 31)
z_ok = ZSplat.new(a: 1, b: 2)
p [child_default.a, child_default.b, child_default.c]
p [child_explicit.a, child_explicit.b, child_explicit.c]
p [block_default.a, block_default.b, block_default.c]
p [z_ok.a, z_ok.b]
begin
  r = ChildRecord.new(a: 10, c: 30, z: 1)
  p [:accepted_child, r.a, r.b, r.c]
rescue ArgumentError
  p :child_unknown_kw
end
begin
  r = BlockRecord.new(a: 11, c: 31, z: 1)
  p [:accepted_block, r.a, r.b, r.c]
rescue ArgumentError
  p :block_unknown_kw
end
begin
  r = ZSplat.new(a: 1, b: 2, c: 3)
  p [:accepted_zsplat, r.a, r.b]
rescue ArgumentError
  p :zsplat_unknown_kw
end
"#;

/// Shapes empirically proven wrong on Spinel master (must stay refused):
/// - `super(**opts)` into `StandardError` passes `{}` positionally and raises
///   `TypeError: no implicit conversion of Hash into String` on Spinel.
/// - `def initialize(...); super(...); end` on `StandardError` fails to compile
///   on Spinel when `new` is called with multiple arities.
pub const SPINEL_WRONG_ORDINARY_SUPER: &str =
    "class ExternalSuperError < StandardError; def initialize; opts = {}; super(**opts); end; end\n";

pub const SPINEL_WRONG_FULL_SUPER: &str =
    "class ExternalFullSuperError < StandardError; def initialize(...); super(...); end; end\n";
