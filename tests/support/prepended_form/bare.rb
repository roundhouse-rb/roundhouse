module Form
  class Bare
    include ::ActiveModel::Model
    include ::ActiveModel::Attributes

    attribute :zone, :string
    attribute :limit, :integer, default: 3
    attr_accessor :note

    def label = "#{zone}/#{limit}/#{note}"
    def self.made = new(zone: "m", note: "n")
  end
end
