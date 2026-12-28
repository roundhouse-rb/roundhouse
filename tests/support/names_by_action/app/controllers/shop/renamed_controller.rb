module Shop
  class RenamedController < ApplicationController
    def show
      render plain: presenter.special_note
    end

    def action_name
      "special"
    end

    private

    def presenter
      "Shop::Renamed::#{action_name.camelize}Presenter".constantize.new(params)
    end
  end
end
