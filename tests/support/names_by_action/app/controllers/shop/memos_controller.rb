module Shop
  class MemosController < ApplicationController
    before_action :set_presenter

    def first
      render plain: @presenter.first_note
    end

    def second
      render plain: "#{@presenter.second_note} #{both}"
    end

    def third
      render plain: both
    end

    def fourth
    end

    private

    def both
      @presenter.title
    end

    def set_presenter
      klass = "#{controller_path.classify}#{params[:action].classify}Presenter"
      @presenter = klass.constantize.new(params)
    rescue NameError
      @presenter = ApplicationPresenter.new(params)
    end
  end
end
