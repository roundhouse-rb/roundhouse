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
"##;

pub const SCRIPT: &str = r##"h = PacketHolder.new(PacketTail.new)
shown = [
  h.opt(1, b: 3, c: 4), h.opt(1), h.blk(4) { |x| x + 1 }, h.anon(1, b: 4), h.named(1, b: 3), h.dyn(:req, 1, k: 3), h.dyn_anon(:req, 2, k: 5),
  PacketGhost.new(PacketTail.new).opt(1, b: 2), PacketSquare.build(3, tall: 4).draw("red", thick: 9), PacketSquare.build(3).draw("red")
].map(&:inspect).join(" ")
want = '[:opt, 1, 3, {c: 4}] [:opt, 1, 1, {}] [:blk, 4, 5] [:opt, 1, 4, {}] [:opt, 1, 3, {}] [:req, 1, 3] [:req, 2, 5] ' \
  '[:opt, 1, 2, {}] [[3, 4], "red", 9] [[3, 3], "red", 1]'
raise shown unless shown == want
puts "argument packets passed"
"##;

pub fn app() -> emit_and_run::Overlay {
    emit_and_run::real_blog().write("app/models/packets.rb", PACKETS)
}
