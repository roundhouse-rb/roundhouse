module Shop
  class GetsController < ApplicationController
    def show
      render plain: "#{one.new(params).get_note} #{two.new(params).get_note}"
    end

    private

    def one
      Object.const_get("Shop::Get#{action_name.camelize}Presenter")
    end

    def two
      Shop.const_get("Get#{action_name.camelize}Presenter")
    end
  end
end
