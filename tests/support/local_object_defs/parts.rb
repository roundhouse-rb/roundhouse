class Parts
  NONE = "none"

  class Joined
    def self.of(texts) = texts.map(&:to_i).join("-")
  end

  def self.of(given)
    key = "outer"
    left = given.dup

    def left.take!(name)
      key = (1..3).map { |i| delete("#{name}(#{i}i)") }
      return NONE unless key.any?
      Joined.of(key)
    end

    def left.both = [take!("a"), self.take!("b")]

    taken = left.both
    [taken, left.take!("a"), left.size, key, given.size].inspect
  end

  def self.history(text) = Form::History.new({ "name" => "h", "start_date" => text }).label
end
