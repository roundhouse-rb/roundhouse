module Products
  module Product
    class ShowPresenter < ApplicationPresenter
      def title
        "show"
      end

      def product_id
        @params[:id].to_i + 1
      end
    end
  end
end
