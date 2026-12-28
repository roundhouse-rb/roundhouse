module Shop
  class AliasedController < ApplicationController
    def show
      render plain: "#{presenter.aliased_note} #{action_name}"
    end

    def action_name
      "custom"
    end

    private

    def presenter
      "Shop::Aliased#{params[:action].camelize}Presenter".constantize.new(params)
    end
  end
end
