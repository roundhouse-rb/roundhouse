module Shop
  class ReadersController < ApplicationController
    before_action :load_presenter, only: [:show, :edit]
    attr_reader :presenter
    helper_method :presenter

    def show
      @note = presenter.reader_note
    end

    def edit
      render :show if presenter.title == "never"
      @note = presenter.edit_note
    end

    private

    def load_presenter
      name = "#{controller_name.singularize}_#{action_name}".camelize
      @presenter = Shop.const_get("#{name}Presenter").new(params)
    end
  end
end
