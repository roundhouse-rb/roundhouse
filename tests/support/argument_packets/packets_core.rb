class Kinds
  def arr(...) = Array.new(...)
  def hsh(...) = Hash.new(...)
  def set(...) = Set.new(...)
  def rng(...) = Range.new(...)
  def enu(...) = Enumerator.new(...)
  def laz(...) = Enumerator::Lazy.new(...)
  def cha(...) = Enumerator::Chain.new(...)
  def str(...) = String.new(...)
  def tim(...) = Time.new(...)
end
