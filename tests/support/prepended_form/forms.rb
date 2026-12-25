module Form
  class Scheme
    module AfterInitialize
      def initialize(params_row = {})
        params = params_row.dup
        params[:limit] = 10 unless params.key?(:limit)
        @given = params_row.size
        super(params)
      end

      def given = @given
    end

    include ::ActiveModel::Model
    include ::ActiveModel::Attributes

    attribute :zone, :string, default: "utc"
    attribute :limit, :integer
    attribute :on, :date
    validates :zone, presence: true

    prepend AfterInitialize

    def label = "#{zone}/#{limit.inspect}/#{on}/#{given}"
  end
end
