module Form
  class History
    module AfterInitialize
      def initialize(params_row = {})
        params = params_row.dup

        def params.format_date!(key:, default_day: Date.new(2025, 1, 1))
          self[key] = self[key].present? ? Date.parse(self[key]) : default_day
        end

        params.format_date!(key: "start_date", default_day: Date.new(2024, 12, 25))
        params.format_date!(key: "end_date")
        super(params)
      end
    end

    include ::ActiveModel::Model
    attr_accessor :name, :start_date, :end_date

    prepend AfterInitialize

    def label = "#{name}/#{start_date}/#{end_date}"
  end
end
