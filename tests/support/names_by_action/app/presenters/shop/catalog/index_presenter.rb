module Shop
  module Catalog
    class IndexPresenter < ApplicationPresenter
      def kind
        "index"
      end

      def count
        3
      end
    end
  end
end
