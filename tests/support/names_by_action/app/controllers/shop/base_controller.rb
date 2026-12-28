module Shop
  class BaseController < ApplicationController
    layout false
    helper_method :presenter

    def show
      render :show
    end

    def orphan
      render plain: presenter.title
    end

    private

    def presenter
      @presenter ||= presenter_class.new(params)
    end

    def presenter_class
      "#{controller_path.camelize.singularize}::#{action_name.camelize}Presenter".constantize
    rescue NameError
      ApplicationPresenter
    end
  end
end
