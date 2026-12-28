module Shop
  class SafesController < ApplicationController
    def show
      render plain: finder.new(params).safe_note
    end

    def other
      render plain: finder.nil? ? "nothing" : "something"
    end

    private

    def finder
      "Shop::Safe#{action_name.camelize}Presenter".safe_constantize
    end
  end
end
