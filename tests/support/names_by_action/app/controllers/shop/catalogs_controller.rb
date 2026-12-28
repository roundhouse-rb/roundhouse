module Shop
  class CatalogsController < BaseController
    def index
      render plain: "#{label} #{presenter.count}"
    end

    def edit
      render plain: "#{label} #{presenter.title}"
    end

    private

    def label
      presenter.kind
    end
  end
end
