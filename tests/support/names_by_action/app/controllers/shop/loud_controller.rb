module Shop
  class LoudController < ApplicationController
    def show
      render plain: presenter.loud_note
    end

    def other
      render plain: presenter.title
    end

    private

    def presenter
      "Shop::Loud#{action_name.camelize}Presenter".constantize.new(params)
    end
  end
end
