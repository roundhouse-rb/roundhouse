module Shop
  module Catalog
    class ShowPresenter < ApplicationPresenter
      def catalog_id
        "catalog-#{@params[:id]}"
      end
    end
  end
end
