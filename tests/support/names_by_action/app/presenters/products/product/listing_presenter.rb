module Products
  module Product
    class ListingPresenter < ApplicationPresenter
      def title
        "listing"
      end

      def names
        ["a", "b"]
      end
    end
  end
end
