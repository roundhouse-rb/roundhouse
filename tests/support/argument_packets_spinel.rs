//! The argument packets of #2641 Spinel binds as CRuby does. Not those to a class of Ruby's own (`Array.new(...)`): it refuses
//! them, or runs them without the block, so the emit does too.

use super::emit_and_run;

const PACKETS: &str = r##"class PacketTail
  def opt(a, b: 1, **o) = [:opt, a, b, o]
  def req(a, k:) = [:req, a, k]
  def blk(a = 0, &b) = [:blk, a, b&.call(a)]
end

class PacketHolder
  def initialize(inner) = @inner = inner
  def opt(...) = @inner.opt(...)
  def blk(...) = @inner.blk(...)
  def anon(*, **, &) = @inner.opt(*, **, &)
  def named(*a, **k, &b) = @inner.opt(*a, **k, &b)
  def dyn(...) = @inner.public_send(...)
  def dyn_anon(*, **, &) = @inner.public_send(*, **, &)
end

class PacketGhost
  def initialize(inner) = @inner = inner
  def method_missing(name, ...) = @inner.public_send(name, ...)
  def respond_to_missing?(...) = @inner.respond_to?(...)
end

class PacketShape
  def self.build(...) = new(...)
  def draw(...) = paint(...)
end

class PacketSquare < PacketShape
  def initialize(w, tall: w) = @w = [w, tall]
  def paint(c, thick: 1) = [@w, c, thick]
end

class PacketBase
  def self.call(...) = new(...).call
  def call = :base
end

class PacketNamed < PacketBase
  def initialize(name, loud: false)
    @name = name
    @loud = loud
  end
  def call = @loud ? @name.upcase : @name
end
"##;

pub const SCRIPT: &str = r##"h = PacketHolder.new(PacketTail.new)
PACKET_KINDS = { "base" => PacketBase }
shown = [
  h.opt(1, b: 3, c: 4), h.opt(1), h.blk(4) { |x| x + 1 }, h.anon(1, b: 4), h.named(1, b: 3), h.dyn(:req, 1, k: 3), h.dyn_anon(:req, 2, k: 5),
  PacketGhost.new(PacketTail.new).opt(1, b: 2), PacketSquare.build(3, tall: 4).draw("red", thick: 9), PacketSquare.build(3).draw("red"),
  PacketBase.call, PacketNamed.call("ann", loud: true), PACKET_KINDS["base"].call
].map(&:inspect).join(" ")
want = '[:opt, 1, 3, {c: 4}] [:opt, 1, 1, {}] [:blk, 4, 5] [:opt, 1, 4, {}] [:opt, 1, 3, {}] [:req, 1, 3] [:req, 2, 5] ' \
  '[:opt, 1, 2, {}] [[3, 4], "red", 9] [[3, 3], "red", 1] :base "ANN" :base'
raise shown unless shown == want
puts "argument packets passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    // Not beside other tests: `public_send(name, ...)` in a `method_missing` makes Spinel 1993c51234 analyze the whole blog five times
    // as long, and a group of 8 did not end in 57 minutes. To drop once it is as fast as the blog without it.
    emit_and_run::real_blog()
        .write("app/models/packets.rb", PACKETS)
        .built_apart("PacketGhost#method_missing sends a name only the run knows, which multiplies the analysis of a shared build")
}
