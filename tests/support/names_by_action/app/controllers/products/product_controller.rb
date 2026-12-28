module Products
  class ProductController < ApplicationController
    include PresentableConcern

    def show
      render plain: "#{heading} #{presenter.product_id} #{@presenter.product_id}"
    end

    def listing
      render plain: "#{heading} #{presenter.names.join(",")}"
    end

    def plain
      render plain: "#{heading} #{presenter.class.name}"
    end

    private

    def heading
      presenter.title
    end
  end
end
