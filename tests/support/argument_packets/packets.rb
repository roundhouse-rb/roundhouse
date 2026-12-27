class Tail
  def opt(a, b: 1, **o) = [:opt, a, b, o]
  def req(a, k:) = [:req, a, k]
  def blk(a = 0, &b) = [:blk, a, b&.call(a)]
  def hash_last(a, h = nil) = [:hash_last, a, h]
end
class Holder
  attr_reader :inner
  def initialize(inner) = @inner = inner
  def opt(...) = @inner.opt(...)
  def req(...) = @inner.req(...)
  def blk(...) = inner.blk(...)
  def hash_last(...) = @inner.hash_last(...)
  def lead(x, ...) = @inner.opt(x, ...)
  def anon(*, **, &) = @inner.opt(*, **, &)
  def anon_blk(*, **, &) = @inner.blk(*, **, &)
  def kw_only(**) = @inner.opt(1, **)
  def mixed(a, *, **) = @inner.opt(a, *, b: 5, **)
  def named(*a, **k, &b) = @inner.opt(*a, **k, &b)
  def star(*) = @inner.hash_last(*)
  def amp(&) = @inner.blk(3, &)
  def dyn(...) = @inner.public_send(...)
  def dyn_name(...) = @inner.public_send(:req, ...)
  def dyn_self(...) = send(:opt, ...)
  def resp(...) = @inner.respond_to?(...)
end
class Ghost
  def initialize(target) = @target = target
  def method_missing(name, ...)
    if @target.respond_to?(name)
      @target.public_send(name, ...)
    else
      super
    end
  end
  def respond_to_missing?(...) = @target.respond_to?(...) || super
  def through(...) = opt(...)
end
class SplatGhost < BasicObject
  def initialize(target) = @target = target
  def method_missing(*, **, &block)
    if block
      @target.public_send(*, **) { |*a| block.call(*a) }
    else
      @target.public_send(*, **)
    end
  end
  def respond_to_missing?(...) = @target.respond_to?(...)
end
class Shape
  def self.build(...) = new(...)
  def self.make(*, **, &) = new(*, **, &)
  def draw(...) = paint(...)
  def shown = "shape"
end
class Square < Shape
  attr_reader :w
  def initialize(w, tall: w) = (@w = [w, tall])
  def paint(c, thick: 1) = [w, c, thick]
end
class Bare < Shape
  def paint(...) = [:bare, method(:puts).name]
end
module Loud
  def speak(word, times: 2) = super(word, times:) + "!"
  def shout(**o) = super(**o)
end
class Voice
  def speak(word, times: 1) = word * times
  def shout(a: 1, b: 2) = [a, b]
end
class LoudVoice < Voice
  include Loud
end
class CustomErr < StandardError
  def initialize(msg = "m", **opts)
    @opts = opts
    super(msg)
  end
end
class KwErr < StandardError
  def initialize(**opts) = super(**opts)
end
class Gen
  def self.new(*a, **k, &block)
    if block
      o = super(*a, **k, &nil)
      o.got = block.call
      o
    else
      super
    end
  end
  attr_accessor :got
  def initialize(x, y: 0) = @x = [x, y]
  def show = [@x, got]
end
class Pt < Struct.new(:x, :y)
  def self.at(...) = new(...)
end
class UsesHand
  HAND = ->(a, b: 2) { [a, b] }
  def go(...) = HAND.call(...)
  def str(s, ...) = s.to_s.sub(...)
end
